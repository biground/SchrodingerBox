//! `文件 -> 会话资源库` sub-tab: automatic session asset aggregation, filter chips, 2-column
//! media thumbnail grid, compact non-media list, on-demand HTML static snapshot & skeleton
//! preview, and strict `PageConsumer::LibraryInspector` history pagination (`WO-211`).

use std::collections::{BTreeMap, BTreeSet};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::{Duration, Instant};

use nsh_base::input;
use nsh_core::prelude::*;
use workbench_core::model::files::{
    LocalFileLink, is_markdown_path, is_trusted_agy_artifact_path, resolve_workspace_path,
};
use workbench_core::model::{
    DiffLineKind, ImageAttachment, ToolPayload, TranscriptItem, TranscriptPage, UnifiedDiffFile,
    WorkbenchStore, attachments_dir_for_db_path, extract_markdown_artifact_path,
    normalize_workspace_relative_path, resolve_attachment_path, sha256_hex,
    split_trailing_file_paths,
};
use workbench_core::theme::ToolCategory;

use crate::contracts::{FeatureCtx, FilesSubTab, PageConsumer, RightPanelRoute, UiIntent};
use crate::platform_open::{
    build_headless_screenshot_args, canonicalize_regular_file_with_fingerprint_blocking,
    detect_headless_browser, file_cache_fingerprint, file_path_to_file_url, html_thumb_cache_dir,
    open_file_in_os, reveal_file_in_os, strip_windows_verbatim_prefix,
};
use crate::store::PageDirection;
use crate::theme::{NshTheme, ToastTone, current_theme, with_neutral_focus};

use super::{WorkspaceController, show_workspace_toast};

const PNG_SIGNATURE: &[u8; 8] = b"\x89PNG\r\n\x1a\n";
/// Maximum bytes read when parsing an HTML file's structural skeleton off the UI thread (`P1-8`).
pub const MAX_HTML_SKELETON_READ_BYTES: usize = 24 * 1024;
/// Upper bound waiting for a headless browser screenshot child before killing it (`P1-8`).
const HTML_SNAPSHOT_TIMEOUT: Duration = Duration::from_secs(8);

/// Complete target identity isolating Library inspector history pages, HTML preview details,
/// pagination loading state, and late async callbacks across local workspaces, remote hosts,
/// and identical `thread_id`s (`P1-10`, `P2-03`).
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct LibraryTargetKey {
    pub is_remote: bool,
    pub host_id: Option<String>,
    pub workspace_scope: String,
    pub thread_id: String,
}

fn normalize_library_workspace_scope(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    let cleaned = strip_windows_verbatim_prefix(PathBuf::from(trimmed));
    let mut norm = cleaned.to_string_lossy().replace('\\', "/");
    while norm.len() > 1 && norm.ends_with('/') && !norm.ends_with(":/") {
        norm.pop();
    }
    if cfg!(windows) {
        norm = norm.to_ascii_lowercase();
    }
    norm
}

/// Constructs the exact [`LibraryTargetKey`] for the currently active thread in `store` (`P1-10`).
pub fn active_library_target_key(store: &WorkbenchStore) -> Option<LibraryTargetKey> {
    if let Some(remote) = store.active_remote_thread.as_ref() {
        return Some(LibraryTargetKey {
            is_remote: true,
            host_id: Some(remote.host_id.clone()),
            workspace_scope: remote.shared_workspace_id.clone(),
            thread_id: remote.summary.thread_id.clone(),
        });
    }
    if store.is_remote_composer_target() {
        return None;
    }
    let thread = store.active_display_thread()?;
    Some(local_library_target_key_for_thread(store, &thread.id))
}

/// Constructs the local [`LibraryTargetKey`] for a specific local `thread_id` (`P1-10`).
pub fn local_library_target_key_for_thread(
    store: &WorkbenchStore,
    thread_id: &str,
) -> LibraryTargetKey {
    let ws_scope = store
        .thread_worktree_for(thread_id)
        .map(|wt| wt.path.clone())
        .filter(|p| !p.trim().is_empty())
        .or_else(|| {
            store
                .threads
                .iter()
                .find(|t| t.id == thread_id)
                .or_else(|| {
                    store
                        .viewing_archived_thread
                        .as_ref()
                        .filter(|t| t.id == thread_id)
                })
                .and_then(|t| {
                    store
                        .workspaces
                        .iter()
                        .find(|w| w.id == t.workspace_id)
                        .map(|w| w.path.clone())
                        .filter(|p| !p.trim().is_empty())
                        .or_else(|| Some(t.workspace_id.clone()))
                })
        })
        .unwrap_or_default();
    LibraryTargetKey {
        is_remote: false,
        host_id: None,
        workspace_scope: normalize_library_workspace_scope(&ws_scope),
        thread_id: thread_id.to_owned(),
    }
}

/// Filter chip selection for `会话资源库`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum LibraryFilter {
    #[default]
    All,
    Produced,
    Referenced,
    Media,
    Files,
}

impl LibraryFilter {
    pub const ALL: [Self; 5] = [
        Self::All,
        Self::Produced,
        Self::Referenced,
        Self::Media,
        Self::Files,
    ];

    pub const fn label(self) -> &'static str {
        match self {
            Self::All => "全部",
            Self::Produced => "已产生",
            Self::Referenced => "已引用",
            Self::Media => "媒体",
            Self::Files => "文件",
        }
    }

    pub fn matches(self, asset: &SessionAsset) -> bool {
        match self {
            Self::All => true,
            Self::Produced => asset.origin != AssetOrigin::Referenced,
            Self::Referenced => asset.was_referenced,
            Self::Media => asset.is_media(),
            Self::Files => !asset.is_media(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum LibraryViewMode {
    #[default]
    Grid,
    List,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum AssetOrigin {
    Referenced,
    Modified,
    Generated,
}

impl AssetOrigin {
    pub const fn label(self) -> &'static str {
        match self {
            Self::Generated => "生成",
            Self::Modified => "修改",
            Self::Referenced => "引用",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AssetKind {
    Image,
    Video,
    Audio,
    Html,
    Code,
    Document,
    Other,
}

impl AssetKind {
    pub fn from_path(path: &str) -> Self {
        let ext = Path::new(path)
            .extension()
            .and_then(|e| e.to_str())
            .map(|s| s.to_ascii_lowercase());
        match ext.as_deref() {
            Some("png" | "jpg" | "jpeg" | "webp" | "gif" | "bmp" | "svg" | "ico") => Self::Image,
            Some("mp4" | "webm" | "mov" | "mkv" | "avi" | "m4v") => Self::Video,
            Some("mp3" | "wav" | "ogg" | "flac" | "m4a" | "aac") => Self::Audio,
            Some("html" | "htm") => Self::Html,
            Some(
                "rs" | "ts" | "tsx" | "js" | "jsx" | "mjs" | "cjs" | "py" | "go" | "c" | "cc"
                | "cpp" | "cxx" | "h" | "hpp" | "java" | "kt" | "cs" | "swift" | "sql" | "wgsl"
                | "glsl" | "hlsl" | "sh" | "bash" | "zsh" | "ps1" | "bat" | "cmd" | "toml" | "json"
                | "yaml" | "yml" | "css" | "scss" | "less" | "xml" | "vue" | "svelte",
            ) => Self::Code,
            Some("md" | "markdown" | "txt" | "rst" | "log" | "csv") => Self::Document,
            _ => Self::Other,
        }
    }

    pub const fn is_media(self) -> bool {
        matches!(self, Self::Image | Self::Video | Self::Audio)
    }

    pub const fn supports_image_thumbnail(self) -> bool {
        matches!(self, Self::Image)
    }

    pub const fn view_mode(self) -> LibraryViewMode {
        if self.is_media() {
            LibraryViewMode::Grid
        } else {
            LibraryViewMode::List
        }
    }

    pub const fn short_type_tag(self) -> &'static str {
        match self {
            Self::Image => "图片",
            Self::Video => "视频",
            Self::Audio => "音频",
            Self::Html => "HTML",
            Self::Code => "代码",
            Self::Document => "文档",
            Self::Other => "文件",
        }
    }
}

/// Provenance anchor pointing to the thread & reply/item that produced or referenced an asset.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AssetSourceLocation {
    pub source_thread_id: String,
    pub source_host_id: Option<String>,
    pub source_shared_workspace_id: Option<String>,
    pub source_thread_title: Option<String>,
    pub target_item_id: Option<String>,
    pub target_item_seq: Option<i64>,
}

impl AssetSourceLocation {
    pub fn is_valid(&self) -> bool {
        !self.source_thread_id.trim().is_empty()
    }

    pub fn has_item_anchor(&self) -> bool {
        self.target_item_id
            .as_deref()
            .map(str::trim)
            .is_some_and(|s| !s.is_empty())
    }

    pub fn should_show_jump_button(
        &self,
        active_thread_id: Option<&str>,
        active_remote_host_id: Option<&str>,
    ) -> bool {
        if !self.is_valid() {
            return false;
        }
        if self.has_item_anchor() {
            return true;
        }
        self.source_host_id.as_deref() != active_remote_host_id
            || active_thread_id != Some(self.source_thread_id.as_str())
    }
}

/// One aggregated session file asset shown in `会话资源库`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionAsset {
    pub key: String,
    pub name: String,
    pub display_path: String,
    pub resolved_path: Option<PathBuf>,
    pub origin: AssetOrigin,
    pub was_referenced: bool,
    pub kind: AssetKind,
    pub inline_excerpt: Option<String>,
    pub image_attachment: Option<ImageAttachment>,
    pub diff_stats: Option<(usize, usize)>,
    pub source: Option<AssetSourceLocation>,
}

impl SessionAsset {
    fn referenced(raw: &str, root: Option<&str>, is_remote: bool) -> Option<Self> {
        let (key, display_path, resolved_path) =
            normalize_asset_path_and_resolve(raw, root, is_remote)?;
        let name = Path::new(&display_path)
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or(&display_path)
            .to_owned();
        Some(Self {
            key,
            name,
            kind: AssetKind::from_path(&display_path),
            display_path,
            resolved_path,
            origin: AssetOrigin::Referenced,
            was_referenced: true,
            inline_excerpt: None,
            image_attachment: None,
            diff_stats: None,
            source: None,
        })
    }

    pub fn is_media(&self) -> bool {
        self.kind.is_media() || self.image_attachment.is_some()
    }

    pub fn view_mode(&self) -> LibraryViewMode {
        if self.image_attachment.is_some() {
            LibraryViewMode::Grid
        } else if self.resolved_path.is_some() && is_absolute_asset_path(&self.display_path) {
            LibraryViewMode::List
        } else {
            self.kind.view_mode()
        }
    }

    pub fn display_origin(&self, active_filter: LibraryFilter) -> AssetOrigin {
        if active_filter == LibraryFilter::Referenced && self.was_referenced {
            AssetOrigin::Referenced
        } else {
            self.origin
        }
    }

    pub fn is_workspace_relative(&self) -> bool {
        !self.display_path.is_empty()
            && !is_absolute_asset_path(&self.display_path)
            && self.image_attachment.is_none()
            && normalize_workspace_relative_path(Path::new(&self.display_path)).is_some()
    }

    pub fn allows_inline_preview(&self) -> bool {
        self.image_attachment.is_some()
            || self.is_workspace_relative()
            || (is_markdown_path(&self.display_path)
                && self
                    .resolved_path
                    .as_deref()
                    .is_some_and(is_trusted_agy_artifact_path))
    }

    /// Resolves a safe local `file:///` URI for rendering in NSH's `image()`.
    pub fn thumbnail_uri(&self, workspace_root: Option<&str>, is_remote: bool) -> Option<String> {
        if is_remote {
            return None;
        }
        if let Some(ref att) = self.image_attachment {
            let db_path = crate::runtime::bootstrap_snapshot()?.db_path?;
            let att_dir = attachments_dir_for_db_path(&db_path);
            let thumb_rel = att.thumbnail_rel_path();
            if let Ok(thumb_abs) = resolve_attachment_path(&att_dir, &thumb_rel)
                && thumb_abs.is_file()
            {
                return Some(file_path_to_file_url(&thumb_abs));
            }
            if let Ok(orig_abs) = resolve_attachment_path(&att_dir, &att.rel_path)
                && orig_abs.is_file()
            {
                return Some(file_path_to_file_url(&orig_abs));
            }
            return None;
        }
        if !self.kind.supports_image_thumbnail() {
            return None;
        }
        let root = workspace_root.filter(|r| !r.trim().is_empty())?;
        if !self.is_workspace_relative() {
            return None;
        }
        let (canon, _) = resolve_workspace_path(Path::new(root), &self.display_path, false).ok()?;
        canon.is_file().then(|| file_path_to_file_url(&canon))
    }
}

/// Partitioned Library render model separating 2-column media thumbnails from compact list rows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LibrarySectionLayout<'a> {
    pub media_grid: Vec<&'a SessionAsset>,
    pub file_list: Vec<&'a SessionAsset>,
    pub show_section_headers: bool,
}

impl<'a> LibrarySectionLayout<'a> {
    pub fn total_len(&self) -> usize {
        self.media_grid.len() + self.file_list.len()
    }

    pub fn is_empty(&self) -> bool {
        self.media_grid.is_empty() && self.file_list.is_empty()
    }
}

pub fn partition_library_assets<'a>(
    assets: &'a [SessionAsset],
    filter: LibraryFilter,
    query: &str,
) -> LibrarySectionLayout<'a> {
    let q_lower = query.trim().to_ascii_lowercase();
    let mut media_grid = Vec::new();
    let mut file_list = Vec::new();
    for asset in assets {
        if !filter.matches(asset) {
            continue;
        }
        if !q_lower.is_empty()
            && !asset.name.to_ascii_lowercase().contains(&q_lower)
            && !asset.display_path.to_ascii_lowercase().contains(&q_lower)
        {
            continue;
        }
        match asset.view_mode() {
            LibraryViewMode::Grid => media_grid.push(asset),
            LibraryViewMode::List => file_list.push(asset),
        }
    }
    let show_section_headers = !media_grid.is_empty() && !file_list.is_empty();
    LibrarySectionLayout {
        media_grid,
        file_list,
        show_section_headers,
    }
}

pub fn format_file_list_meta(asset: &SessionAsset) -> String {
    let tag = asset.kind.short_type_tag();
    let parent = Path::new(&asset.display_path)
        .parent()
        .and_then(|p| p.to_str())
        .map(str::trim)
        .filter(|p| !p.is_empty() && *p != ".");
    match parent {
        Some(dir) => format!("{tag} · {dir}"),
        None if asset.display_path != asset.name && !asset.display_path.is_empty() => {
            format!("{tag} · {}", asset.display_path)
        }
        None => format!("{tag} · 根目录"),
    }
}

/// Lightweight parsed HTML structural summary used as immediate skeleton fallback.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HtmlSkeletonPreview {
    pub title: String,
    pub headings: Vec<String>,
    pub lines: Vec<String>,
}

/// Pure in-memory HTML detail preview state populated asynchronously off the UI thread (`P1-8`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HtmlDetailState {
    pub key: String,
    pub display_name: String,
    pub workspace_root: Option<String>,
    pub display_path: String,
    pub raw_resolved_path: Option<PathBuf>,
    pub resolved_path: Option<PathBuf>,
    pub loading: bool,
    pub skeleton: Option<HtmlSkeletonPreview>,
    pub snapshot_path: Option<PathBuf>,
    pub error: Option<String>,
    pub generation: u64,
}

/// Reads at most [`MAX_HTML_SKELETON_READ_BYTES`] from `path` to build an [`HtmlSkeletonPreview`]
/// without risking unbounded memory or UI-thread stalls on huge HTML bundles (`P1-8`).
pub fn read_html_skeleton_bounded(
    path: &Path,
    fallback_title: &str,
) -> Option<HtmlSkeletonPreview> {
    let file = std::fs::File::open(path).ok()?;
    let mut buf = Vec::new();
    let _ = file
        .take(MAX_HTML_SKELETON_READ_BYTES as u64)
        .read_to_end(&mut buf)
        .ok()?;
    let raw = String::from_utf8_lossy(&buf);
    Some(parse_html_skeleton(&raw, fallback_title))
}

/// Pure in-memory lexical precheck for HTML preview inputs (`P2-07`: zero filesystem I/O on UI
/// thread; full canonicalization, file-type check, and trusted-root enforcement run inside
/// background `blocking`).
pub fn precheck_html_preview_input_syntax(
    workspace_root: Option<&str>,
    display_path: &str,
    resolved: Option<&Path>,
) -> Result<(), String> {
    let trimmed = display_path.trim();
    if trimmed.is_empty() && resolved.is_none() {
        return Err("缺少有效的本地 HTML 文件路径".to_owned());
    }
    if trimmed.contains('\0') {
        return Err("HTML 预览路径包含非法字符".to_owned());
    }
    if !trimmed.is_empty() && !is_absolute_asset_path(trimmed) {
        if workspace_root.filter(|r| !r.trim().is_empty()).is_none() {
            return Err("当前会话未绑定本地工作区，拒绝预览相对 HTML 路径".to_owned());
        }
        if normalize_workspace_relative_path(Path::new(trimmed)).is_none() {
            return Err("HTML 预览相对路径越界或非法".to_owned());
        }
    }
    Ok(())
}

/// Validates that an HTML preview target stays strictly inside the active local workspace or a
/// trusted Agy artifact directory, returning `(canonical_path, fingerprint)` in a single
/// background-only helper (`P1-8` / `P2-07`). Call exclusively from `blocking` tasks.
pub fn resolve_html_preview_with_fingerprint_blocking(
    workspace_root: Option<&str>,
    display_path: &str,
    resolved: Option<&Path>,
) -> Result<(PathBuf, Option<(u64, u32, u64)>), String> {
    precheck_html_preview_input_syntax(workspace_root, display_path, resolved)?;
    let trimmed = display_path.trim();
    if !trimmed.is_empty() && !is_absolute_asset_path(trimmed) {
        let Some(root) = workspace_root.filter(|r| !r.trim().is_empty()) else {
            return Err("当前会话未绑定本地工作区，拒绝预览相对 HTML 路径".to_owned());
        };
        let (canon, _) = resolve_workspace_path(Path::new(root), trimmed, false)
            .map_err(|err| format!("HTML 预览路径越界或不可读：{err}"))?;
        let (canon, fp) = canonicalize_regular_file_with_fingerprint_blocking(&canon)
            .map_err(|_| "目标 HTML 文件不存在或不是普通文件".to_owned())?;
        return Ok((canon, fp));
    }
    let abs = resolved
        .map(Path::to_path_buf)
        .unwrap_or_else(|| PathBuf::from(trimmed));
    let (canon, fp) = canonicalize_regular_file_with_fingerprint_blocking(&abs)
        .map_err(|err| format!("无法访问目标 HTML 文件：{err}"))?;
    if is_trusted_agy_artifact_path(&canon) {
        return Ok((canon, fp));
    }
    if let Some(root) = workspace_root.filter(|r| !r.trim().is_empty())
        && let Ok(canon_root) = std::fs::canonicalize(root)
        && canon.starts_with(&canon_root)
    {
        return Ok((canon, fp));
    }
    Err("安全限制：仅允许预览当前工作区或受信任产物目录内的 HTML 文件".to_owned())
}

/// Validates that an HTML preview target stays strictly inside the active local workspace or a
/// trusted Agy artifact directory, rejecting `..` traversal and arbitrary outside paths (`P1-8`/`P2-7`).
pub fn validate_html_preview_path(
    workspace_root: Option<&str>,
    display_path: &str,
    resolved: Option<&Path>,
) -> Result<PathBuf, String> {
    resolve_html_preview_with_fingerprint_blocking(workspace_root, display_path, resolved)
        .map(|(canon, _)| canon)
}

pub fn parse_html_skeleton(raw_html: &str, fallback_title: &str) -> HtmlSkeletonPreview {
    let title = extract_html_tag_inner(raw_html, "title")
        .map(|s| decode_basic_html_entities(s.trim()))
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| fallback_title.to_owned());

    let mut headings = Vec::new();
    for tag in ["h1", "h2", "h3"] {
        if headings.len() >= 3 {
            break;
        }
        if let Some(inner) = extract_html_tag_inner(raw_html, tag) {
            let cleaned = strip_html_tags(&inner);
            let cleaned = cleaned.trim();
            if !cleaned.is_empty() && !headings.iter().any(|h| h == cleaned) {
                headings.push(cleaned.chars().take(64).collect());
            }
        }
    }

    let stripped = strip_script_and_style(raw_html);
    let plain = strip_html_tags(&stripped);
    let mut lines = Vec::new();
    for line in plain.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed == title {
            continue;
        }
        if lines.iter().any(|existing: &String| existing == trimmed) {
            continue;
        }
        lines.push(trimmed.chars().take(120).collect());
        if lines.len() >= 8 {
            break;
        }
    }

    HtmlSkeletonPreview {
        title,
        headings,
        lines,
    }
}

fn extract_html_tag_inner<'a>(html: &'a str, tag: &str) -> Option<&'a str> {
    let lower = html.to_ascii_lowercase();
    let open_pat = format!("<{tag}");
    let start_idx = lower.find(&open_pat)?;
    let after_open = &lower[start_idx + open_pat.len()..];
    let gt_rel = after_open.find('>')?;
    let content_start = start_idx + open_pat.len() + gt_rel + 1;
    let close_pat = format!("</{tag}");
    let close_rel = lower[content_start..].find(&close_pat)?;
    html.get(content_start..content_start + close_rel)
}

fn strip_script_and_style(html: &str) -> String {
    let mut current = html.to_owned();
    for tag in ["script", "style", "svg"] {
        loop {
            let lower = current.to_ascii_lowercase();
            let open_pat = format!("<{tag}");
            let Some(start) = lower.find(&open_pat) else {
                break;
            };
            let close_pat = format!("</{tag}>");
            if let Some(end_rel) = lower[start..].find(&close_pat) {
                let end = start + end_rel + close_pat.len();
                current.replace_range(start..end, "\n");
            } else {
                current.truncate(start);
                break;
            }
        }
    }
    current
}

fn strip_html_tags(input: &str) -> String {
    let mut out = String::with_capacity(input.len().min(4096));
    let mut in_tag = false;
    for ch in input.chars() {
        match ch {
            '<' => {
                in_tag = true;
                if !out.ends_with('\n') {
                    out.push('\n');
                }
            }
            '>' => {
                in_tag = false;
            }
            _ if !in_tag => out.push(ch),
            _ => {}
        }
    }
    decode_basic_html_entities(&out)
}

fn decode_basic_html_entities(input: &str) -> String {
    input
        .replace("&nbsp;", " ")
        .replace("&amp;", "&")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
}

/// Deterministic cache key for an HTML snapshot keyed by `(canonical_path, mtime, len)`.
pub fn html_snapshot_cache_key(path: &Path, mtime_secs: u64, mtime_nanos: u32, len: u64) -> String {
    let raw = format!(
        "html-thumb-v1|{}|{mtime_secs}|{mtime_nanos}|{len}",
        path.to_string_lossy()
    );
    sha256_hex(raw.as_bytes())
}

pub fn html_snapshot_cache_path(
    path: &Path,
    mtime_secs: u64,
    mtime_nanos: u32,
    len: u64,
) -> PathBuf {
    let hash = html_snapshot_cache_key(path, mtime_secs, mtime_nanos, len);
    html_thumb_cache_dir().join(format!("{hash}.png"))
}

fn is_valid_png_bytes(bytes: &[u8]) -> bool {
    bytes.len() > 32 && bytes.starts_with(PNG_SIGNATURE)
}

/// Captures or reuses a cached 320x200 PNG snapshot of a local HTML file off the UI thread
/// with an explicit bounded timeout (`P1-8`). Never caches failures.
pub fn load_or_capture_html_snapshot_blocking(path: &Path) -> Result<PathBuf, String> {
    let (mtime_secs, mtime_nanos, len) =
        file_cache_fingerprint(path).ok_or_else(|| "无法读取 HTML 文件元数据".to_owned())?;
    let cache_path = html_snapshot_cache_path(path, mtime_secs, mtime_nanos, len);
    if let Ok(bytes) = std::fs::read(&cache_path)
        && is_valid_png_bytes(&bytes)
    {
        return Ok(cache_path);
    }
    let browser = detect_headless_browser()
        .ok_or_else(|| "未检测到可用的无头浏览器（Edge/Chrome），已降级显示结构骨架".to_owned())?;
    if let Some(parent) = cache_path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let profile_dir = std::env::temp_dir().join(format!(
        "sb-html-snap-{}",
        &html_snapshot_cache_key(path, mtime_secs, mtime_nanos, len)[..12]
    ));
    let _ = std::fs::create_dir_all(&profile_dir);
    let url = file_path_to_file_url(path);
    let args = build_headless_screenshot_args("--headless=new", &cache_path, &profile_dir, &url);
    let mut cmd = std::process::Command::new(browser);
    cmd.args(args)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000);
    }
    let mut child = match cmd.spawn() {
        Ok(c) => c,
        Err(err) => {
            let _ = std::fs::remove_dir_all(&profile_dir);
            return Err(format!("无法启动无头浏览器生成快照：{err}"));
        }
    };
    let deadline = Instant::now() + HTML_SNAPSHOT_TIMEOUT;
    let mut succeeded = false;
    let mut timed_out = false;
    loop {
        match child.try_wait() {
            Ok(Some(status)) => {
                succeeded = status.success();
                break;
            }
            Ok(None) => {
                if Instant::now() >= deadline {
                    let _ = child.kill();
                    let _ = child.wait();
                    timed_out = true;
                    break;
                }
                std::thread::sleep(Duration::from_millis(50));
            }
            Err(_) => {
                let _ = child.kill();
                let _ = child.wait();
                break;
            }
        }
    }
    let _ = std::fs::remove_dir_all(&profile_dir);
    if timed_out {
        return Err("HTML 快照生成超时（8 秒），可点击重试或直接打开文件".to_owned());
    }
    if succeeded
        && let Ok(bytes) = std::fs::read(&cache_path)
        && is_valid_png_bytes(&bytes)
    {
        return Ok(cache_path);
    }
    Err("HTML 快照生成失败，已显示结构骨架，可点击重试".to_owned())
}

/// Extracts `@path/to/file.ext` mentions from text.
pub fn extract_at_file_mentions(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    let bytes = text.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] == b'@' {
            let valid_before = i == 0 || bytes[i - 1].is_ascii_whitespace() || bytes[i - 1] == b'(';
            if valid_before {
                let start = i + 1;
                let mut end = start;
                while end < bytes.len() {
                    let ch = text[end..].chars().next().unwrap_or(' ');
                    if ch.is_whitespace()
                        || matches!(
                            ch,
                            '，' | '。'
                                | '；'
                                | '、'
                                | '：'
                                | '！'
                                | '？'
                                | '"'
                                | '\''
                                | '<'
                                | '>'
                                | ')'
                                | ']'
                                | ','
                                | ';'
                                | '`'
                        )
                    {
                        break;
                    }
                    end += ch.len_utf8();
                }
                let raw = text[start..end].trim_end_matches(['.', ':', ')']);
                if looks_like_file_path(raw) && !out.iter().any(|p| p == raw) {
                    out.push(raw.to_owned());
                }
                i = end;
                continue;
            }
        }
        i += 1;
    }
    out
}

fn extract_explicit_file_paths(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut seen = BTreeSet::new();
    let mut add = |path: String| {
        if !path.is_empty() && !path.contains('\0') && seen.insert(path.clone()) {
            out.push(path);
        }
    };
    for (index, span) in text.split('`').enumerate() {
        let quoted = index % 2 == 1;
        for token in span.split(|c: char| {
            c.is_whitespace()
                || matches!(
                    c,
                    '(' | ')' | '"' | '\'' | '<' | '>' | '，' | '。' | '、' | '：' | '；'
                )
        }) {
            let token = token.trim_end_matches([',', ';', '.']);
            let file_uri = token
                .get(..7)
                .is_some_and(|s| s.eq_ignore_ascii_case("file://"));
            if !token.starts_with(['@', '['])
                && (file_uri || quoted || token.contains(['/', '\\']) || is_apk_path(token))
                && let Some(link) = LocalFileLink::parse(token)
                && (file_uri || looks_like_file_path(&link.path))
            {
                add(link.path);
            }
        }
    }
    for destination in text.split("](").skip(1) {
        let Some((raw, _)) = destination.split_once(')') else {
            continue;
        };
        let raw = raw.trim().trim_matches(['<', '>']);
        if let Some(link) = LocalFileLink::parse(raw)
            && looks_like_file_path(&link.path)
        {
            add(link.path);
        }
    }
    out
}

fn is_apk_path(path: &str) -> bool {
    path.rsplit_once('.')
        .is_some_and(|(_, ext)| ext.eq_ignore_ascii_case("apk"))
}

fn looks_like_file_path(raw: &str) -> bool {
    let trimmed = raw.trim();
    if trimmed.is_empty()
        || trimmed.len() > 260
        || trimmed.contains("://")
        || trimmed.starts_with("http")
        || trimmed.starts_with("thread:")
        || trimmed.starts_with("workbench:")
        || trimmed.starts_with("mailto:")
        || trimmed.contains('\n')
        || trimmed.contains('\r')
    {
        return false;
    }
    let Some(ext) = Path::new(trimmed).extension().and_then(|e| e.to_str()) else {
        return false;
    };
    (1..=12).contains(&ext.len()) && ext.chars().all(|c| c.is_ascii_alphanumeric())
}

fn strip_workspace_prefix<'a>(
    abs_norm: &'a str,
    root_trim: &str,
    ignore_ascii_case: bool,
) -> Option<&'a str> {
    let prefix = abs_norm.get(..root_trim.len())?;
    let matches = if ignore_ascii_case {
        prefix.eq_ignore_ascii_case(root_trim)
    } else {
        prefix == root_trim
    };
    if !matches {
        return None;
    }
    abs_norm[root_trim.len()..].strip_prefix('/')
}

fn is_absolute_asset_path(path: &str) -> bool {
    Path::new(path).is_absolute()
        || path.starts_with('/')
        || path.starts_with(r"\\")
        || matches!(path.as_bytes(), [drive, b':', b'/' | b'\\', ..] if drive.is_ascii_alphabetic())
}

fn normalize_asset_path_and_resolve(
    raw: &str,
    workspace_root: Option<&str>,
    is_remote: bool,
) -> Option<(String, String, Option<PathBuf>)> {
    let trimmed = raw
        .trim()
        .trim_matches(['"', '\'', '`'])
        .trim_start_matches("./");
    if trimmed.is_empty() || trimmed.contains('\0') {
        return None;
    }
    let path_obj = Path::new(trimmed);
    let absolute = is_absolute_asset_path(trimmed);
    let resolved = if is_remote {
        None
    } else if absolute {
        Some(path_obj.to_path_buf())
    } else {
        workspace_root
            .filter(|r| !r.trim().is_empty())
            .map(|root| PathBuf::from(root).join(trimmed))
    };

    let display_path = if let (Some(root), Some(abs)) = (
        workspace_root.filter(|r| !r.trim().is_empty()),
        resolved.as_ref(),
    ) {
        let root_clean = strip_windows_verbatim_prefix(PathBuf::from(root));
        let root_norm = root_clean.to_string_lossy().replace('\\', "/");
        let root_trim = root_norm.trim_end_matches('/');
        let abs_clean = strip_windows_verbatim_prefix(abs.clone());
        let abs_norm = abs_clean.to_string_lossy().replace('\\', "/");
        if let Some(rel) = strip_workspace_prefix(&abs_norm, root_trim, cfg!(windows)) {
            normalize_workspace_relative_path(Path::new(rel)).unwrap_or(abs_norm)
        } else if !absolute {
            normalize_workspace_relative_path(Path::new(trimmed))
                .unwrap_or_else(|| trimmed.replace('\\', "/"))
        } else {
            abs_norm
        }
    } else if !absolute {
        normalize_workspace_relative_path(Path::new(trimmed))
            .unwrap_or_else(|| trimmed.replace('\\', "/"))
    } else {
        trimmed.replace('\\', "/")
    };

    let key = display_path.to_ascii_lowercase();
    Some((key, display_path, resolved))
}

fn excerpt_from_diff_file(file: &UnifiedDiffFile) -> Option<String> {
    let mut lines = Vec::new();
    for hunk in &file.hunks {
        for line in &hunk.lines {
            if line.kind == DiffLineKind::Removed {
                continue;
            }
            lines.push(line.content.clone());
            if lines.len() >= 12 {
                return Some(lines.join("\n"));
            }
        }
    }
    (!lines.is_empty()).then(|| lines.join("\n"))
}

fn diff_file_origin(file: &UnifiedDiffFile) -> AssetOrigin {
    if file.deletions == 0
        && file.additions > 0
        && file
            .hunks
            .first()
            .is_some_and(|h| h.header.starts_with("@@ -0,0"))
    {
        AssetOrigin::Generated
    } else {
        AssetOrigin::Modified
    }
}

pub fn resolve_turn_reply_anchor_index(transcript: &[TranscriptItem], item_idx: usize) -> usize {
    if !matches!(transcript.get(item_idx), Some(TranscriptItem::ToolCall(_))) {
        return item_idx;
    }
    let mut latest_reply_idx = None;
    for (idx, item) in transcript.iter().enumerate().skip(item_idx + 1) {
        match item {
            TranscriptItem::UserMessage { .. } => break,
            TranscriptItem::AssistantMessage {
                content,
                blocks,
                is_streaming: false,
                ..
            } if !content.trim().is_empty() || !blocks.is_empty() => {
                latest_reply_idx = Some(idx);
            }
            _ => {}
        }
    }
    latest_reply_idx.unwrap_or(item_idx)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum AssetSourcePriority {
    ThreadOnly = 0,
    ReferencedMention = 1,
    TextOrCommandMention = 2,
    DirectWriteTool = 3,
}

fn extract_tool_file_paths(summary: &str, detail: &str) -> Vec<String> {
    let mut out = Vec::new();
    let trimmed_summary = summary.trim().trim_matches(['"', '\'', '`']);
    if !trimmed_summary.contains(' ') && looks_like_file_path(trimmed_summary) {
        out.push(trimmed_summary.to_owned());
    }
    for cand in extract_explicit_file_paths(summary)
        .into_iter()
        .chain(extract_explicit_file_paths(detail))
    {
        if !out.iter().any(|existing| existing == &cand) {
            out.push(cand);
        }
    }
    out
}

/// Aggregates all produced & referenced session assets across confirmed changes, archived pages,
/// `PageConsumer::LibraryInspector` isolated history pages, resident transcript, and active draft.
pub fn collect_session_assets(
    store: &WorkbenchStore,
    workspace_root: Option<&str>,
    inspector_pages: &[TranscriptPage],
) -> Vec<SessionAsset> {
    let is_remote = store.is_remote_composer_target();
    let remote_meta = store.active_remote_thread.as_ref().map(|r| {
        (
            r.host_id.clone(),
            r.shared_workspace_id.clone(),
            r.summary.title.clone(),
        )
    });
    let mut order = Vec::new();
    let mut map: BTreeMap<String, SessionAsset> = BTreeMap::new();
    let mut best_sources: BTreeMap<String, (AssetSourcePriority, AssetSourceLocation)> =
        BTreeMap::new();

    let mut upsert =
        |raw_path: &str,
         origin: AssetOrigin,
         was_referenced: bool,
         excerpt: Option<String>,
         diff_stats: Option<(usize, usize)>,
         image_attachment: Option<ImageAttachment>,
         source: Option<(AssetSourcePriority, AssetSourceLocation)>| {
            let Some(asset) = SessionAsset::referenced(raw_path, workspace_root, is_remote) else {
                return;
            };
            let key = &asset.key;
            if let Some((priority, src)) = source
                && src.is_valid()
            {
                match best_sources.get(key) {
                    Some((existing_prio, _)) if *existing_prio > priority => {}
                    _ => {
                        best_sources.insert(key.clone(), (priority, src));
                    }
                }
            }
            if let Some(existing) = map.get_mut(key) {
                if origin > existing.origin {
                    existing.origin = origin;
                }
                existing.was_referenced |= was_referenced;
                if existing.inline_excerpt.is_none() && excerpt.is_some() {
                    existing.inline_excerpt = excerpt;
                }
                if diff_stats.is_some() {
                    existing.diff_stats = diff_stats;
                }
                if existing.image_attachment.is_none() && image_attachment.is_some() {
                    existing.image_attachment = image_attachment;
                    existing.kind = AssetKind::Image;
                }
            } else {
                order.push(key.clone());
                map.insert(
                    key.clone(),
                    SessionAsset {
                        origin,
                        was_referenced,
                        kind: if image_attachment.is_some() {
                            AssetKind::Image
                        } else {
                            asset.kind
                        },
                        inline_excerpt: excerpt,
                        image_attachment,
                        diff_stats,
                        ..asset
                    },
                );
            }
        };

    if let Some(thread) = store.active_display_thread() {
        let source_thread_id = thread.id.clone();
        let source_host_id = remote_meta.as_ref().map(|(h, _, _)| h.clone());
        let source_shared_workspace_id = remote_meta.as_ref().map(|(_, ws, _)| ws.clone());
        let source_thread_title = (!thread.title.trim().is_empty())
            .then(|| thread.title.clone())
            .or_else(|| {
                remote_meta
                    .as_ref()
                    .map(|(_, _, t)| t.clone())
                    .filter(|t| !t.trim().is_empty())
            });

        let thread_only_source = AssetSourceLocation {
            source_thread_id: source_thread_id.clone(),
            source_host_id: source_host_id.clone(),
            source_shared_workspace_id: source_shared_workspace_id.clone(),
            source_thread_title: source_thread_title.clone(),
            target_item_id: None,
            target_item_seq: None,
        };

        for file in thread.confirmed_file_changes() {
            upsert(
                &file.path,
                diff_file_origin(&file),
                false,
                excerpt_from_diff_file(&file),
                Some((file.additions, file.deletions)),
                None,
                Some((AssetSourcePriority::ThreadOnly, thread_only_source.clone())),
            );
        }

        // P1-10: Remote threads MUST NEVER scan local `LibraryInspector` history pages.
        let inspector_slices: Vec<(Vec<TranscriptItem>, Vec<i64>)> = if is_remote {
            Vec::new()
        } else {
            inspector_pages
                .iter()
                .filter(|page| page.thread_id == source_thread_id)
                .map(|page| {
                    let items = page.items.iter().map(|s| s.item.clone()).collect();
                    let seqs = page.items.iter().map(|s| s.item_seq).collect();
                    (items, seqs)
                })
                .collect()
        };

        let scan_items = |items: &[TranscriptItem],
                          explicit_seqs: Option<&[i64]>,
                          is_resident_page: bool,
                          upsert: &mut dyn FnMut(
            &str,
            AssetOrigin,
            bool,
            Option<String>,
            Option<(usize, usize)>,
            Option<ImageAttachment>,
            Option<(AssetSourcePriority, AssetSourceLocation)>,
        )| {
            for (item_idx, item) in items.iter().enumerate() {
                let target_idx = resolve_turn_reply_anchor_index(items, item_idx);
                let item_source = items.get(target_idx).map(|target_item| {
                    let target_item_id = target_item.id().to_owned();
                    let target_item_seq = explicit_seqs
                        .and_then(|seqs| seqs.get(target_idx).copied())
                        .or_else(|| {
                            if is_resident_page && !is_remote {
                                store
                                    .active_thread_item_seqs
                                    .get(&target_item_id)
                                    .copied()
                                    .or_else(|| {
                                        thread
                                            .earliest_loaded_seq
                                            .map(|base| base.saturating_add(target_idx as i64))
                                    })
                                    .or_else(|| {
                                        (!store.persistence_backed)
                                            .then_some((target_idx as i64) + 1)
                                    })
                            } else {
                                None
                            }
                        });
                    AssetSourceLocation {
                        source_thread_id: source_thread_id.clone(),
                        source_host_id: source_host_id.clone(),
                        source_shared_workspace_id: source_shared_workspace_id.clone(),
                        source_thread_title: source_thread_title.clone(),
                        target_item_id: Some(target_item_id),
                        target_item_seq,
                    }
                });
                let with_prio =
                    |prio: AssetSourcePriority| item_source.clone().map(|src| (prio, src));
                match item {
                    TranscriptItem::UserMessage {
                        content, images, ..
                    } => {
                        let (body, paths) = split_trailing_file_paths(content);
                        for mention in extract_at_file_mentions(body)
                            .into_iter()
                            .chain(extract_explicit_file_paths(body))
                            .chain(
                                paths
                                    .into_iter()
                                    .filter(|file| file.can_reveal())
                                    .map(|file| file.path),
                            )
                        {
                            upsert(
                                &mention,
                                AssetOrigin::Referenced,
                                true,
                                None,
                                None,
                                None,
                                with_prio(AssetSourcePriority::ReferencedMention),
                            );
                        }
                        for att in images {
                            let rel = format!("attachments/{}", att.display_name());
                            upsert(
                                &rel,
                                AssetOrigin::Referenced,
                                true,
                                None,
                                None,
                                Some(att.clone()),
                                with_prio(AssetSourcePriority::ReferencedMention),
                            );
                        }
                    }
                    TranscriptItem::ToolCall(rec) => match &rec.payload {
                        ToolPayload::Diff { files } if rec.status.is_succeeded() => {
                            for file in files {
                                if file.confirmed {
                                    upsert(
                                        &file.path,
                                        diff_file_origin(file),
                                        false,
                                        excerpt_from_diff_file(file),
                                        Some((file.additions, file.deletions)),
                                        None,
                                        with_prio(AssetSourcePriority::DirectWriteTool),
                                    );
                                }
                            }
                        }
                        ToolPayload::ReadResult { path, preview, .. } => {
                            let excerpt = (!preview.trim().is_empty()).then(|| preview.clone());
                            upsert(
                                path,
                                AssetOrigin::Referenced,
                                true,
                                excerpt,
                                None,
                                None,
                                with_prio(AssetSourcePriority::ReferencedMention),
                            );
                        }
                        ToolPayload::Text { detail } => {
                            let is_edit =
                                rec.category == ToolCategory::Edit && rec.status.is_succeeded();
                            let is_read = rec.category == ToolCategory::Read;
                            if let Some(art_path) = extract_markdown_artifact_path(rec) {
                                let (orig, prio) = if is_edit {
                                    (AssetOrigin::Generated, AssetSourcePriority::DirectWriteTool)
                                } else {
                                    (
                                        AssetOrigin::Referenced,
                                        AssetSourcePriority::ReferencedMention,
                                    )
                                };
                                upsert(
                                    &art_path,
                                    orig,
                                    !is_edit,
                                    None,
                                    None,
                                    None,
                                    with_prio(prio),
                                );
                            }
                            if is_edit || is_read {
                                for cand in extract_tool_file_paths(&rec.summary, detail) {
                                    let (orig, prio) = if is_edit {
                                        let lower = rec.tool_name.to_ascii_lowercase();
                                        let o = if lower.contains("write")
                                            || lower.contains("create")
                                            || lower.contains("new")
                                        {
                                            AssetOrigin::Generated
                                        } else {
                                            AssetOrigin::Modified
                                        };
                                        (o, AssetSourcePriority::DirectWriteTool)
                                    } else {
                                        (
                                            AssetOrigin::Referenced,
                                            AssetSourcePriority::ReferencedMention,
                                        )
                                    };
                                    upsert(&cand, orig, is_read, None, None, None, with_prio(prio));
                                }
                            }
                        }
                        ToolPayload::Command { output, .. } if rec.status.is_succeeded() => {
                            for cand in extract_explicit_file_paths(output) {
                                let kind = AssetKind::from_path(&cand);
                                if kind == AssetKind::Html || kind.is_media() || is_apk_path(&cand)
                                {
                                    upsert(
                                        &cand,
                                        AssetOrigin::Generated,
                                        false,
                                        None,
                                        None,
                                        None,
                                        with_prio(AssetSourcePriority::TextOrCommandMention),
                                    );
                                }
                            }
                        }
                        _ => {}
                    },
                    TranscriptItem::AssistantMessage { content, .. } => {
                        for cand in extract_explicit_file_paths(content)
                            .into_iter()
                            .chain(extract_at_file_mentions(content))
                        {
                            let kind = AssetKind::from_path(&cand);
                            let (origin, prio) = if kind == AssetKind::Html || kind.is_media() {
                                (
                                    AssetOrigin::Generated,
                                    AssetSourcePriority::TextOrCommandMention,
                                )
                            } else {
                                (
                                    AssetOrigin::Referenced,
                                    AssetSourcePriority::ReferencedMention,
                                )
                            };
                            upsert(
                                &cand,
                                origin,
                                origin == AssetOrigin::Referenced,
                                None,
                                None,
                                None,
                                with_prio(prio),
                            );
                        }
                    }
                    _ => {}
                }
            }
        };

        for (items, seqs) in &inspector_slices {
            scan_items(items, Some(seqs), false, &mut upsert);
        }
        for page in &thread.archived_history_pages {
            scan_items(page.as_slice(), None, false, &mut upsert);
        }
        scan_items(thread.transcript.as_slice(), None, true, &mut upsert);
    }

    let draft_key = store.active_composer_draft_key();
    for mention in extract_at_file_mentions(store.draft_for(draft_key.as_deref())) {
        upsert(
            &mention,
            AssetOrigin::Referenced,
            true,
            None,
            None,
            None,
            None,
        );
    }
    for att in store.draft_images_for(draft_key.as_deref()) {
        let rel = format!("attachments/{}", att.display_name());
        upsert(
            &rel,
            AssetOrigin::Referenced,
            true,
            None,
            None,
            Some(att.clone()),
            None,
        );
    }

    let mut assets: Vec<SessionAsset> = order
        .into_iter()
        .filter_map(|key| {
            let mut asset = map.remove(&key)?;
            asset.source = best_sources.remove(&key).map(|(_, src)| src);
            Some(asset)
        })
        .collect();
    assets.sort_by_key(|a| {
        let visual_rank = match a.kind {
            AssetKind::Image => 0u8,
            AssetKind::Video => 1,
            AssetKind::Audio => 2,
            AssetKind::Html => 3,
            AssetKind::Code => 4,
            AssetKind::Document => 5,
            AssetKind::Other => 6,
        };
        let origin_rank = match a.origin {
            AssetOrigin::Generated => 0u8,
            AssetOrigin::Modified => 1,
            AssetOrigin::Referenced => 2,
        };
        (origin_rank, visual_rank)
    });
    assets
}

/// Dispatches an isolated `PageConsumer::LibraryInspector` history load for the active local
/// thread (never competing with `PageConsumer::Transcript`), guarded by single-flight state
/// keyed by complete [`LibraryTargetKey`] (`P1-10`, `P2-03`, `P2-14`).
pub fn request_library_older_history(cx: &FeatureCtx, ctl: &WorkspaceController) -> bool {
    let target = {
        let model = cx.store.model.borrow();
        let Some(target_key) = active_library_target_key(&model) else {
            return false;
        };
        if target_key.is_remote {
            return false;
        }
        model.active_display_thread().and_then(|thread| {
            let cursor = ctl
                .earliest_inspector_seq_for(&target_key)
                .or(thread.earliest_loaded_seq)
                .filter(|&s| s > 1)?;
            Some((target_key, thread.id.clone(), cursor))
        })
    };
    let Some((target_key, thread_id, before_seq)) = target else {
        return false;
    };
    // C02 / F06: self-healing guard — if `library_history_loading` belongs to a stale target
    // (e.g. thread migrated workspace/worktree root R1 -> R2 before a reactive sync fired) OR
    // `PageCoordinatorState` no longer holds ANY valid active, pending-dispatch, or queued
    // `PageConsumer::LibraryInspector` request (orphaned loading lock), clear it automatically
    // before dispatching the fresh request.
    if ctl.is_library_history_loading() {
        let loading_target_stale = ctl
            .library_history_loading
            .borrow()
            .as_ref()
            .is_some_and(|st| st.target != target_key);
        let coord_has_inspector =
            super::coord_has_any_inspector_work(&cx.store.page_coordinator.borrow());
        if loading_target_stale || !coord_has_inspector {
            ctl.clear_library_history_loading();
        }
    }
    let base_gen = cx
        .store
        .page_coordinator
        .borrow()
        .inspector_older_generation;
    if !ctl.begin_library_history_load_for(target_key.clone(), before_seq, base_gen) {
        return false;
    }
    cx.dispatch(UiIntent::LoadOlderTranscript {
        consumer: PageConsumer::LibraryInspector,
        thread_id: thread_id.clone(),
        before_seq,
        limit: 50,
    });
    // B02 / C02: verify the request actually entered `PageCoordinatorState` (in-flight,
    // pending-dispatch, or queued) and bind the exact generation of that coordinator entry. If
    // synchronously rejected (no live transport, immediate `Disconnected`, or shutdown closing),
    // clear loading immediately and return `false` so loading never gets stuck.
    let (active_in_coord, dispatched_gen) = {
        let coord = cx.store.page_coordinator.borrow();
        let active = coord.is_page_active_for(
            PageConsumer::LibraryInspector,
            None,
            &thread_id,
            PageDirection::Older,
            before_seq,
        );
        let gen_id = super::coord_find_inspector_older_generation(&coord, &thread_id, before_seq)
            .unwrap_or(coord.inspector_older_generation);
        (active, gen_id)
    };
    if !active_in_coord {
        ctl.clear_library_history_loading();
        return false;
    }
    ctl.bind_library_history_loading_generation(&target_key, before_seq, dispatched_gen);
    true
}

/// Renders the `文件 -> 会话资源库` sub-tab.
pub fn render_library_subtab(cx: FeatureCtx, ctl: Rc<WorkspaceController>) -> AnyElement {
    let theme = current_theme();
    let ui_font = px(theme.typo.ui_sm_size.max(15.));
    let hover_bg = theme.hover;

    let filter = ctl.library_filter.get();
    let query = ctl.library_query.get();

    let (
        active_target_key,
        is_remote,
        workspace_root,
        active_tid,
        active_remote_host,
        active_remote_scope,
        has_older_history,
        assets,
    ) = {
        let model = cx.store.model.borrow();
        let target_key = active_library_target_key(&model);
        let is_remote = model.is_remote_composer_target();
        let ws_root = (!is_remote)
            .then(|| model.active_thread_workspace().map(|w| w.path.clone()))
            .flatten();
        let active_tid = model.active_display_thread().map(|t| t.id.clone());
        let active_remote_host = model
            .active_remote_thread
            .as_ref()
            .map(|r| r.host_id.clone());
        let active_remote_scope = model
            .active_remote_thread
            .as_ref()
            .map(|r| (r.host_id.clone(), r.shared_workspace_id.clone()))
            .or_else(|| {
                model
                    .remote_new_thread_draft
                    .as_ref()
                    .map(|d| (d.host_id.clone(), d.shared_workspace_id.clone()))
            });
        // P1-10: strictly isolate inspector pages by full `LibraryTargetKey` and NEVER scan
        // local inspector pages while viewing a remote thread.
        let pages = if is_remote {
            Vec::new()
        } else {
            target_key
                .as_ref()
                .map(|k| ctl.inspector_pages_for(k))
                .unwrap_or_default()
        };
        let has_older = !is_remote
            && model.active_display_thread().is_some_and(|t| {
                let earliest = target_key
                    .as_ref()
                    .and_then(|k| ctl.earliest_inspector_seq_for(k))
                    .or(t.earliest_loaded_seq);
                earliest.is_some_and(|s| s > 1)
            });
        let assets = collect_session_assets(&model, ws_root.as_deref(), &pages);
        (
            target_key,
            is_remote,
            ws_root,
            active_tid,
            active_remote_host,
            active_remote_scope,
            has_older,
            assets,
        )
    };

    // P1-10: only render HTML detail when active `LibraryTargetKey` matches its owning target
    // and we are in a local session — never leak local HTML details onto same-ID remote threads.
    let html_detail = if !is_remote
        && ctl.html_detail_target_scope.borrow().as_ref() == active_target_key.as_ref()
        && active_target_key.is_some()
    {
        ctl.html_detail_state.borrow().clone()
    } else {
        None
    };
    if let Some(detail) = html_detail {
        return render_html_detail_view(cx, ctl, &theme, ui_font, detail);
    }

    let loading_older = active_target_key
        .as_ref()
        .is_some_and(|k| ctl.is_library_history_loading_for(k));
    let layout = partition_library_assets(&assets, filter, &query);
    let ctl_search = Rc::clone(&ctl);

    let search_and_filters = view()
        .test_id("workspace-library-toolbar")
        .w_full()
        .px(px(12.))
        .py(px(8.))
        .border_b_1()
        .border_color(theme.line)
        .flex_shrink_0()
        .flex()
        .flex_col()
        .gap(px(8.))
        .child(
            input()
                .test_id("input-library-search")
                .w_full()
                .h(px(34.))
                .px(px(10.))
                .rounded(theme.r_control)
                .bg(theme.inset)
                .border_1()
                .border_color(theme.line)
                .text_size(ui_font)
                .text_color(theme.text)
                .placeholder("筛选资源文件名或路径…")
                .value(query.clone())
                .on_change(move |text: &str| {
                    ctl_search.library_query.set(text.to_owned());
                }),
        )
        .child(
            view()
                .w_full()
                .flex()
                .flex_row()
                .flex_wrap()
                .items_center()
                .gap(px(6.))
                .children(LibraryFilter::ALL.into_iter().enumerate().map(|(ix, f)| {
                    let on = f == filter;
                    let ctl_f = Rc::clone(&ctl);
                    with_neutral_focus(
                        view()
                            .test_id(&format!("btn-library-filter-{ix}"))
                            .px(px(8.))
                            .py(px(4.))
                            .rounded(theme.r_chip)
                            .bg(if on { theme.raised } else { theme.inset })
                            .border_1()
                            .border_color(if on { theme.brand } else { theme.line })
                            .cursor_pointer()
                            .hover(move |s| s.bg(hover_bg))
                            .on_press(move || ctl_f.library_filter.set(f))
                            .child(
                                text(f.label())
                                    .text_size(ui_font)
                                    .font_weight(if on {
                                        FontWeight::SEMIBOLD
                                    } else {
                                        FontWeight::NORMAL
                                    })
                                    .text_color(if on { theme.text } else { theme.text_muted }),
                            ),
                        &theme,
                    )
                })),
        );

    let mut body = scroll()
        .test_id("workspace-library-scroll")
        .flex_1()
        .min_h(px(0.))
        .w_full()
        .p(px(12.))
        .flex()
        .flex_col()
        .gap(px(10.));

    if has_older_history {
        let cx_more = cx.clone();
        let ctl_more = Rc::clone(&ctl);
        body = body.child(with_neutral_focus(
            view()
                .test_id("btn-library-load-older-history")
                .w_full()
                .px(px(10.))
                .py(px(6.))
                .rounded(theme.r_control)
                .bg(theme.inset)
                .border_1()
                .border_color(theme.line)
                .cursor_pointer()
                .hover(move |s| s.bg(hover_bg))
                .on_press(move || {
                    let _ = request_library_older_history(&cx_more, &ctl_more);
                })
                .flex()
                .items_center()
                .justify_center()
                .child(
                    text(if loading_older {
                        "正在扫描更早历史消息中的资源…"
                    } else {
                        "扫描更早历史消息中的资源（LibraryInspector 隔离分页）"
                    })
                    .text_size(ui_font)
                    .text_color(if loading_older {
                        theme.text_muted
                    } else {
                        theme.brand
                    }),
                ),
            &theme,
        ));
    }

    if layout.is_empty() {
        body = body.child(
            view()
                .test_id("workspace-library-empty")
                .w_full()
                .py(px(24.))
                .px(px(12.))
                .rounded(theme.r_shell)
                .bg(theme.inset)
                .border_1()
                .border_color(theme.line)
                .flex()
                .flex_col()
                .items_center()
                .gap(px(6.))
                .child(
                    text(if assets.is_empty() {
                        "当前会话暂无已聚合的文件或媒体资源"
                    } else {
                        "没有符合筛选条件的资源"
                    })
                    .text_size(ui_font)
                    .text_color(theme.text_muted),
                ),
        );
    } else {
        // 1. Two-column 16:10 media thumbnail grid.
        if !layout.media_grid.is_empty() {
            if layout.show_section_headers {
                body = body.child(
                    text(SharedString::from(format!(
                        "媒体资源 ({})",
                        layout.media_grid.len()
                    )))
                    .text_size(ui_font)
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(theme.text_muted),
                );
            }
            for (row_ix, pair) in layout.media_grid.chunks(2).enumerate() {
                let mut grid_row = view()
                    .test_id(&format!("library-media-row-{row_ix}"))
                    .w_full()
                    .flex()
                    .flex_row()
                    .gap(px(8.));
                for (col_ix, asset) in pair.iter().enumerate() {
                    grid_row = grid_row.child(render_media_grid_card(
                        &cx,
                        &theme,
                        ui_font,
                        asset,
                        filter,
                        workspace_root.as_deref(),
                        is_remote,
                        row_ix * 2 + col_ix,
                    ));
                }
                if pair.len() == 1 {
                    grid_row = grid_row.child(view().flex_1());
                }
                body = body.child(grid_row);
            }
        }

        // 2. Compact single-column non-media file list.
        if !layout.file_list.is_empty() {
            if layout.show_section_headers {
                body = body.child(
                    text(SharedString::from(format!(
                        "文件与文档 ({})",
                        layout.file_list.len()
                    )))
                    .text_size(ui_font)
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(theme.text_muted),
                );
            }
            for (ix, asset) in layout.file_list.into_iter().enumerate() {
                body = body.child(render_file_list_row(
                    &cx,
                    Rc::clone(&ctl),
                    &theme,
                    ui_font,
                    asset,
                    filter,
                    workspace_root.as_deref(),
                    active_tid.as_deref(),
                    active_remote_host.as_deref(),
                    active_remote_scope.as_ref(),
                    is_remote,
                    ix,
                ));
            }
        }
    }

    view()
        .test_id("workspace-library-subtab")
        .size_full()
        .flex()
        .flex_col()
        .overflow_hidden()
        .child(search_and_filters)
        .child(body)
        .into_element()
}

#[allow(clippy::too_many_arguments)]
fn render_media_grid_card(
    cx: &FeatureCtx,
    theme: &NshTheme,
    ui_font: Points,
    asset: &SessionAsset,
    filter: LibraryFilter,
    workspace_root: Option<&str>,
    is_remote: bool,
    idx: usize,
) -> AnyElement {
    let thumb_uri = asset.thumbnail_uri(workspace_root, is_remote);
    let origin = asset.display_origin(filter);
    let resolved_open = asset.resolved_path.clone();
    let cx_open = cx.clone();
    let hover_bg = theme.hover;

    let thumb_surface: AnyElement = if let Some(uri) = thumb_uri {
        view()
            .w_full()
            .h(px(110.))
            .bg(theme.inset)
            .overflow_hidden()
            .child(
                image(SharedString::from(uri))
                    .size_full()
                    .object_fit(ResizeMode::Cover),
            )
            .into_element()
    } else {
        view()
            .w_full()
            .h(px(110.))
            .bg(theme.inset)
            .flex()
            .items_center()
            .justify_center()
            .child(
                text(asset.kind.short_type_tag())
                    .text_size(ui_font)
                    .text_color(theme.text_faint),
            )
            .into_element()
    };

    with_neutral_focus(
        view()
            .test_id(&format!("library-media-card-{idx}"))
            .flex_1()
            .min_w(px(0.))
            .rounded(theme.r_control)
            .bg(theme.raised)
            .border_1()
            .border_color(theme.line)
            .overflow_hidden()
            .cursor_pointer()
            .hover(move |s| s.bg(hover_bg))
            .on_press(move || {
                if let Some(ref p) = resolved_open
                    && p.is_file()
                {
                    if let Err(err) = open_file_in_os(p) {
                        show_workspace_toast(&cx_open.store, ToastTone::Error, err);
                    }
                } else {
                    show_workspace_toast(
                        &cx_open.store,
                        ToastTone::Info,
                        if is_remote {
                            "远端媒体暂不支持本机打开，请在工作区目录或来源会话查看"
                        } else {
                            "该媒体文件在本机不存在或已被移动"
                        },
                    );
                }
            })
            .flex()
            .flex_col()
            .child(thumb_surface)
            .child(
                view()
                    .w_full()
                    .p(px(8.))
                    .flex()
                    .flex_col()
                    .gap(px(4.))
                    .child(
                        text(SharedString::from(asset.name.clone()))
                            .text_size(ui_font)
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(theme.text)
                            .truncate(),
                    )
                    .child(
                        text(SharedString::from(format!(
                            "{} · {}",
                            origin.label(),
                            asset.kind.short_type_tag()
                        )))
                        .text_size(ui_font)
                        .text_color(theme.text_muted)
                        .truncate(),
                    ),
            ),
        theme,
    )
    .into_element()
}

#[allow(clippy::too_many_arguments)]
fn render_file_list_row(
    cx: &FeatureCtx,
    ctl: Rc<WorkspaceController>,
    theme: &NshTheme,
    ui_font: Points,
    asset: &SessionAsset,
    filter: LibraryFilter,
    workspace_root: Option<&str>,
    active_tid: Option<&str>,
    active_remote_host: Option<&str>,
    active_remote_scope: Option<&(String, String)>,
    is_remote: bool,
    idx: usize,
) -> AnyElement {
    let hover_bg = theme.hover;
    let origin = asset.display_origin(filter);
    let meta = format_file_list_meta(asset);
    let can_preview = !is_remote && asset.allows_inline_preview();
    let is_html = asset.kind == AssetKind::Html;

    let mut actions = view()
        .w_full()
        .flex()
        .flex_row()
        .flex_wrap()
        .items_center()
        .gap(px(6.));

    if is_html && !is_remote && asset.allows_inline_preview() {
        let ctl_html = Rc::clone(&ctl);
        let cx_html = cx.clone();
        let key_html = asset.key.clone();
        let name_html = asset.name.clone();
        let ws_root_html = workspace_root.map(str::to_owned);
        let disp_html = asset.display_path.clone();
        let resolved_html = asset.resolved_path.clone();
        actions = actions.child(with_neutral_focus(
            view()
                .test_id(&format!("btn-library-html-preview-{idx}"))
                .px(px(8.))
                .py(px(3.))
                .rounded(theme.r_chip)
                .bg(theme.accent_soft)
                .cursor_pointer()
                .hover(move |s| s.bg(hover_bg))
                .on_press(move || {
                    let _ = ctl_html.open_html_detail(
                        &cx_html,
                        key_html.clone(),
                        name_html.clone(),
                        ws_root_html.clone(),
                        disp_html.clone(),
                        resolved_html.clone(),
                    );
                })
                .child(text("快照预览").text_size(ui_font).text_color(theme.brand)),
            theme,
        ));
    } else if can_preview {
        let ctl_prev = Rc::clone(&ctl);
        let cx_prev = cx.clone();
        let rel_prev = asset.display_path.clone();
        actions = actions.child(with_neutral_focus(
            view()
                .test_id(&format!("btn-library-preview-{idx}"))
                .px(px(8.))
                .py(px(3.))
                .rounded(theme.r_chip)
                .bg(theme.panel)
                .border_1()
                .border_color(theme.line_strong)
                .cursor_pointer()
                .hover(move |s| s.bg(hover_bg))
                .on_press(move || {
                    ctl_prev.open_local_file_preview(&cx_prev, rel_prev.clone());
                    cx_prev.dispatch(UiIntent::OpenRightRoute(RightPanelRoute::Files(
                        FilesSubTab::WorkspaceTree,
                    )));
                })
                .child(text("只读预览").text_size(ui_font).text_color(theme.text)),
            theme,
        ));
    } else if is_remote
        && asset.is_workspace_relative()
        && let Some((host_id, sw_id)) = active_remote_scope
    {
        let ctl_prev = Rc::clone(&ctl);
        let cx_prev = cx.clone();
        let h_prev = host_id.clone();
        let sw_prev = sw_id.clone();
        let rel_prev = asset.display_path.clone();
        actions = actions.child(with_neutral_focus(
            view()
                .test_id(&format!("btn-library-remote-preview-{idx}"))
                .px(px(8.))
                .py(px(3.))
                .rounded(theme.r_chip)
                .bg(theme.panel)
                .border_1()
                .border_color(theme.line_strong)
                .cursor_pointer()
                .hover(move |s| s.bg(hover_bg))
                .on_press(move || {
                    ctl_prev.open_remote_file(
                        &cx_prev,
                        h_prev.clone(),
                        sw_prev.clone(),
                        rel_prev.clone(),
                    );
                    cx_prev.dispatch(UiIntent::OpenRightRoute(RightPanelRoute::Files(
                        FilesSubTab::WorkspaceTree,
                    )));
                })
                .child(text("只读预览").text_size(ui_font).text_color(theme.text)),
            theme,
        ));
    }

    {
        let ctl_copy = Rc::clone(&ctl);
        let cx_copy = cx.clone();
        let copy_key = format!("lib:{}", asset.key);
        let copy_path = asset.display_path.clone();
        actions = actions.child(with_neutral_focus(
            view()
                .test_id(&format!("btn-library-copy-path-{idx}"))
                .px(px(8.))
                .py(px(3.))
                .rounded(theme.r_chip)
                .bg(theme.inset)
                .cursor_pointer()
                .hover(move |s| s.bg(hover_bg))
                .on_press(move || {
                    ctl_copy.copy_text_with_toast(
                        &cx_copy,
                        copy_key.clone(),
                        copy_path.clone(),
                        "已复制资源路径",
                    );
                })
                .child(
                    text("复制路径")
                        .text_size(ui_font)
                        .text_color(theme.text_muted),
                ),
            theme,
        ));
    }

    if let Some(ref src) = asset.source
        && src.should_show_jump_button(active_tid, active_remote_host)
    {
        let cx_jump = cx.clone();
        let src_jump = src.clone();
        actions = actions.child(with_neutral_focus(
            view()
                .test_id(&format!("btn-library-jump-source-{idx}"))
                .px(px(8.))
                .py(px(3.))
                .rounded(theme.r_chip)
                .bg(theme.inset)
                .border_1()
                .border_color(theme.line)
                .cursor_pointer()
                .hover(move |s| s.bg(hover_bg))
                .on_press(move || {
                    cx_jump.dispatch(UiIntent::SelectThread {
                        host_id: src_jump.source_host_id.clone(),
                        shared_workspace_id: src_jump.source_shared_workspace_id.clone(),
                        thread_id: src_jump.source_thread_id.clone(),
                        target_seq: src_jump.target_item_seq,
                    });
                })
                .child(
                    text("跳回消息")
                        .text_size(ui_font)
                        .text_color(theme.text_muted),
                ),
            theme,
        ));
    }

    if !is_remote && let Some(ref resolved) = asset.resolved_path {
        let p_open = resolved.clone();
        let cx_open = cx.clone();
        let p_rev = resolved.clone();
        let cx_rev = cx.clone();
        actions = actions
            .child(with_neutral_focus(
                view()
                    .test_id(&format!("btn-library-open-os-{idx}"))
                    .px(px(8.))
                    .py(px(3.))
                    .rounded(theme.r_chip)
                    .bg(theme.inset)
                    .cursor_pointer()
                    .hover(move |s| s.bg(hover_bg))
                    .on_press(move || {
                        if let Err(err) = open_file_in_os(&p_open) {
                            show_workspace_toast(&cx_open.store, ToastTone::Error, err);
                        }
                    })
                    .child(text("打开").text_size(ui_font).text_color(theme.text_muted)),
                theme,
            ))
            .child(with_neutral_focus(
                view()
                    .test_id(&format!("btn-library-reveal-os-{idx}"))
                    .px(px(8.))
                    .py(px(3.))
                    .rounded(theme.r_chip)
                    .bg(theme.inset)
                    .cursor_pointer()
                    .hover(move |s| s.bg(hover_bg))
                    .on_press(move || {
                        if let Err(err) = reveal_file_in_os(&p_rev) {
                            show_workspace_toast(&cx_rev.store, ToastTone::Error, err);
                        }
                    })
                    .child(text("位置").text_size(ui_font).text_color(theme.text_muted)),
                theme,
            ));
    }

    view()
        .test_id(&format!("library-file-row-{idx}"))
        .w_full()
        .p(px(10.))
        .rounded(theme.r_control)
        .bg(theme.raised)
        .border_1()
        .border_color(theme.line)
        .flex()
        .flex_col()
        .gap(px(6.))
        .child(
            view()
                .w_full()
                .flex()
                .flex_row()
                .items_center()
                .justify_between()
                .gap(px(8.))
                .child(
                    view().flex_1().min_w(px(0.)).child(
                        text(SharedString::from(asset.name.clone()))
                            .text_size(ui_font)
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(theme.text)
                            .truncate(),
                    ),
                )
                .child(
                    view()
                        .px(px(6.))
                        .py(px(2.))
                        .rounded(theme.r_chip)
                        .bg(theme.inset)
                        .flex_shrink_0()
                        .child(
                            text(origin.label())
                                .text_size(ui_font)
                                .text_color(theme.text_muted),
                        ),
                ),
        )
        .child(
            text(SharedString::from(meta))
                .text_size(ui_font)
                .text_color(theme.text_muted)
                .truncate(),
        )
        .child(actions)
        .into_element()
}

fn render_html_detail_view(
    cx: FeatureCtx,
    ctl: Rc<WorkspaceController>,
    theme: &NshTheme,
    ui_font: Points,
    detail: HtmlDetailState,
) -> AnyElement {
    let hover_bg = theme.hover;
    let ctl_back = Rc::clone(&ctl);

    let mut body = scroll()
        .test_id("workspace-html-detail-scroll")
        .flex_1()
        .min_h(px(0.))
        .w_full()
        .p(px(12.))
        .flex()
        .flex_col()
        .gap(px(10.));

    if detail.loading {
        body = body.child(
            view()
                .test_id("workspace-html-loading")
                .w_full()
                .p(px(12.))
                .rounded(theme.r_control)
                .bg(theme.inset)
                .border_1()
                .border_color(theme.line)
                .child(
                    text("正在后台解析 HTML 结构并生成静态快照…")
                        .text_size(ui_font)
                        .text_color(theme.text_muted),
                ),
        );
    }

    if let Some(ref snap_path) = detail.snapshot_path {
        body = body.child(
            view()
                .test_id("workspace-html-snapshot-img")
                .w_full()
                .h(px(200.))
                .rounded(theme.r_control)
                .bg(theme.inset)
                .border_1()
                .border_color(theme.line)
                .overflow_hidden()
                .child(
                    image(SharedString::from(file_path_to_file_url(snap_path)))
                        .size_full()
                        .object_fit(ResizeMode::Contain),
                ),
        );
    } else if let Some(skel) = detail.skeleton {
        body = body.child(
            view()
                .test_id("workspace-html-skeleton")
                .w_full()
                .p(px(12.))
                .rounded(theme.r_shell)
                .bg(theme.raised)
                .border_1()
                .border_color(theme.line)
                .flex()
                .flex_col()
                .gap(px(6.))
                .child(
                    text(SharedString::from(skel.title))
                        .text_size(ui_font)
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(theme.text),
                )
                .children(skel.headings.into_iter().map(|h| {
                    text(SharedString::from(format!("• {h}")))
                        .text_size(ui_font)
                        .text_color(theme.brand)
                }))
                .children(skel.lines.into_iter().map(|line| {
                    text(SharedString::from(line))
                        .text_size(ui_font)
                        .text_color(theme.text_muted)
                        .whitespace_normal()
                })),
        );
    }

    if let Some(ref err) = detail.error {
        body = body.child(
            view()
                .test_id("workspace-html-error")
                .w_full()
                .p(px(10.))
                .rounded(theme.r_control)
                .bg(theme.inset)
                .border_1()
                .border_color(theme.line)
                .child(
                    text(SharedString::from(err.clone()))
                        .text_size(ui_font)
                        .text_color(theme.text_muted)
                        .whitespace_normal(),
                ),
        );
    }

    let mut actions = view().w_full().flex().flex_row().flex_wrap().gap(px(8.));

    if !detail.loading && detail.snapshot_path.is_none() && detail.resolved_path.is_some() {
        let ctl_retry = Rc::clone(&ctl);
        let cx_retry = cx.clone();
        actions = actions.child(with_neutral_focus(
            view()
                .test_id("btn-html-retry-snapshot")
                .px(px(10.))
                .py(px(6.))
                .rounded(theme.r_control)
                .bg(theme.accent_soft)
                .cursor_pointer()
                .hover(move |s| s.bg(hover_bg))
                .on_press(move || ctl_retry.retry_html_snapshot(&cx_retry))
                .child(text("重试快照").text_size(ui_font).text_color(theme.brand)),
            theme,
        ));
    }

    if let Some(ref resolved) = detail.resolved_path {
        let p_open = resolved.clone();
        let cx_open = cx.clone();
        let p_rev = resolved.clone();
        let cx_rev = cx.clone();
        actions = actions
            .child(with_neutral_focus(
                view()
                    .test_id("btn-html-open-os")
                    .px(px(10.))
                    .py(px(6.))
                    .rounded(theme.r_control)
                    .bg(theme.brand)
                    .cursor_pointer()
                    .on_press(move || {
                        if let Err(err) = open_file_in_os(&p_open) {
                            show_workspace_toast(&cx_open.store, ToastTone::Error, err);
                        }
                    })
                    .child(
                        text("直接打开文件")
                            .text_size(ui_font)
                            .text_color(theme.brand_fg),
                    ),
                theme,
            ))
            .child(with_neutral_focus(
                view()
                    .test_id("btn-html-reveal-os")
                    .px(px(10.))
                    .py(px(6.))
                    .rounded(theme.r_control)
                    .bg(theme.raised)
                    .border_1()
                    .border_color(theme.line_strong)
                    .cursor_pointer()
                    .hover(move |s| s.bg(hover_bg))
                    .on_press(move || {
                        if let Err(err) = reveal_file_in_os(&p_rev) {
                            show_workspace_toast(&cx_rev.store, ToastTone::Error, err);
                        }
                    })
                    .child(
                        text("打开所在位置")
                            .text_size(ui_font)
                            .text_color(theme.text),
                    ),
                theme,
            ));
    }

    body = body.child(actions);

    view()
        .test_id("workspace-html-detail")
        .size_full()
        .flex()
        .flex_col()
        .overflow_hidden()
        .child(
            view()
                .w_full()
                .px(px(12.))
                .py(px(8.))
                .border_b_1()
                .border_color(theme.line)
                .flex_shrink_0()
                .flex()
                .flex_row()
                .items_center()
                .gap(px(8.))
                .child(with_neutral_focus(
                    view()
                        .test_id("btn-html-detail-back")
                        .px(px(8.))
                        .py(px(4.))
                        .rounded(theme.r_control)
                        .cursor_pointer()
                        .hover(move |s| s.bg(hover_bg))
                        .on_press(move || ctl_back.close_html_detail())
                        .child(
                            text("‹ 返回资源库")
                                .text_size(ui_font)
                                .text_color(theme.text_muted),
                        ),
                    theme,
                ))
                .child(
                    view().flex_1().min_w(px(0.)).child(
                        text(SharedString::from(detail.display_name))
                            .text_size(ui_font)
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(theme.text)
                            .truncate(),
                    ),
                ),
        )
        .child(body)
        .into_element()
}
