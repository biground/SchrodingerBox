//! Worktree Git status/diff primitives, line-level [`DiffAnchor`] codec, large-diff folding plan,
//! and the independent [`PREFLIGHT_SLOT_DIFF_ANNOTATIONS`] preflight reviewer (`WO-211`).
//!
//! Architecture invariants:
//! - Runs independently of whether the right inspector panel is currently mounted or closed.
//! - Registers exclusively under [`PREFLIGHT_SLOT_DIFF_ANNOTATIONS`] without touching `210`'s
//!   [`crate::contracts::PREFLIGHT_SLOT_MESSAGE_ANNOTATIONS`] slot.
//! - Tracks per-`draft_key` request version, `request_id`, and `git_epoch` + short TTL so:
//!   1. Delayed async results for an older `draft_version` or superseded `request_id` NEVER unlock
//!      or mutate a newer draft;
//!   2. Workspace/Git changes invalidate cached `Ready` entries so stale disk diffs are never
//!      bypassed.
//! - Never short-circuits on latched stale anchors before checking remaining anchors for higher-
//!   priority `Blocked` errors or collecting rebind candidates (`Blocked > StaleLocked > Ready`).
//! - Keys `rebind_candidates` strictly by `(thread_id, annotation_id)` to avoid cross-thread collisions.

use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::{Duration, Instant};

use nsh_core::prelude::*;
use workbench_core::model::{DraftAnnotation, UnifiedDiffFile, WorkbenchStore};

use crate::contracts::{
    DIFF_ANNOTATION_TARGET_PREFIX, PREFLIGHT_SLOT_DIFF_ANNOTATIONS, PreflightRevalidateNotice,
    PreflightReviewOutcome, PreflightReviewPort, PreflightReviewRequest,
};
use crate::platform_open::strip_windows_verbatim_prefix;
use crate::store::UiStore;

/// Default maximum rendered lines per file before large-diff folding kicks in
/// (1:1 aligned with `crates/app/src/cards/mod.rs:167`).
pub const DEFAULT_DIFF_MAX_RENDER_LINES: usize = 400;

/// Short validity window for a cached `Ready` preflight verification so `208`'s immediate
/// re-submit after `PreflightRevalidateNotice` succeeds without re-blocking, while later edits
/// on disk (outside `app-nsh`) are always re-checked rather than bypassed forever.
pub const READY_CACHE_TTL: Duration = Duration::from_secs(2);

/// Bounded capacity for per-track `(draft_version, request_id)` watermarks (`N01`).
const MAX_PREFLIGHT_WATERMARKS: usize = 256;

/// Bounded capacity for verified preflight cache entries (`N01`).
const MAX_PREFLIGHT_CACHE_ENTRIES: usize = 256;

/// Worktree Git change classification matching `crates/app/src/right_panel/files.rs`.
#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd, Hash)]
pub enum GitGroup {
    Conflict,
    Unstaged,
    Staged,
    Untracked,
}

impl GitGroup {
    pub const ALL: [Self; 4] = [
        Self::Conflict,
        Self::Unstaged,
        Self::Staged,
        Self::Untracked,
    ];

    pub const fn label(self) -> &'static str {
        match self {
            Self::Conflict => "冲突",
            Self::Unstaged => "未暂存",
            Self::Staged => "已暂存",
            Self::Untracked => "未跟踪",
        }
    }
}

/// One changed file row in the local worktree Git status list.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct GitRow {
    pub group: GitGroup,
    pub path: String,
    pub status: char,
}

/// Snapshot of local worktree Git status and optional selected file patch.
#[derive(Clone, Debug, PartialEq)]
pub struct GitSnapshot {
    pub root: String,
    pub base: String,
    pub rows: Vec<GitRow>,
    pub selected_row: Option<GitRow>,
    pub patch: Option<Result<UnifiedDiffFile, String>>,
}

/// Render line budget plan for a [`UnifiedDiffFile`] enforcing large-diff folding protection.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiffRenderPlan {
    /// Pairs of `(hunk_index, visible_line_count)` to paint.
    pub visible_hunks: Vec<(usize, usize)>,
    pub visible_lines: usize,
    pub omitted_lines: usize,
    pub total_lines: usize,
}

/// Plans visible hunks/lines for `file` under an optional `max_lines` folding cap.
pub fn plan_diff_render_lines(file: &UnifiedDiffFile, max_lines: Option<usize>) -> DiffRenderPlan {
    let total_lines: usize = file.hunks.iter().map(|h| h.lines.len()).sum();
    let Some(limit) = max_lines else {
        let visible_hunks = file
            .hunks
            .iter()
            .enumerate()
            .map(|(ix, h)| (ix, h.lines.len()))
            .collect();
        return DiffRenderPlan {
            visible_hunks,
            visible_lines: total_lines,
            omitted_lines: 0,
            total_lines,
        };
    };

    let mut remaining = limit;
    let mut visible_hunks = Vec::new();
    let mut visible_lines = 0usize;
    for (ix, hunk) in file.hunks.iter().enumerate() {
        if remaining == 0 {
            break;
        }
        let take = hunk.lines.len().min(remaining);
        visible_hunks.push((ix, take));
        visible_lines += take;
        remaining -= take;
    }
    let omitted_lines = total_lines.saturating_sub(visible_lines);
    DiffRenderPlan {
        visible_hunks,
        visible_lines,
        omitted_lines,
        total_lines,
    }
}

/// Builds a stable toggle key for expanding/collapsing a large diff file.
pub fn diff_full_expand_key(scope: &str, path: &str) -> String {
    format!("__diff_full__:{scope}:{path}")
}

fn run_git(root: &str, args: &[&str]) -> Result<String, String> {
    let mut cmd = std::process::Command::new("git");
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000);
    }
    let out = cmd
        .current_dir(root)
        .args(["--no-optional-locks", "--literal-pathspecs"])
        .args(args)
        .output()
        .map_err(|e| e.to_string())?;
    if !out.status.success() {
        return Err(String::from_utf8_lossy(&out.stderr).trim().to_owned());
    }
    String::from_utf8(out.stdout).map_err(|_| "无法以 UTF-8 读取 Git 输出".to_owned())
}

pub fn is_safe_relative_git_path(path: &str) -> bool {
    !path.is_empty()
        && Path::new(path)
            .components()
            .all(|part| matches!(part, std::path::Component::Normal(_)))
}

/// Parses `git status --porcelain=v1 -z --no-renames --untracked-files=all` output.
pub fn parse_git_status(raw: &str) -> Result<Vec<GitRow>, String> {
    use GitGroup::{Conflict, Staged, Unstaged, Untracked};
    let mut rows = Vec::new();
    for rec in raw.split_terminator('\0') {
        let (xy, path) = rec.split_at_checked(3).ok_or("Git 状态记录不完整")?;
        if !is_safe_relative_git_path(path) || !xy.ends_with(' ') {
            return Err("Git 路径无效".to_owned());
        }
        let mut push = |group, status| {
            rows.push(GitRow {
                group,
                status,
                path: path.to_owned(),
            });
        };
        match &xy[..2] {
            "??" => push(Untracked, '?'),
            "DD" | "AU" | "UD" | "UA" | "DU" | "AA" | "UU" => push(Conflict, 'U'),
            _ => {
                let x = xy.as_bytes()[0] as char;
                let y = xy.as_bytes()[1] as char;
                if y != ' ' {
                    push(Unstaged, y);
                }
                if x != ' ' {
                    push(Staged, x);
                }
            }
        }
    }
    rows.sort_by_key(|r| r.group);
    Ok(rows)
}

/// Resolves the current HEAD commit hash (or unborn branch label) for `root`.
pub fn git_base(root: &str) -> Result<String, String> {
    run_git(root, &["rev-parse", "--verify", "HEAD"])
        .map(|s| s.trim().to_owned())
        .or_else(|_| {
            run_git(root, &["symbolic-ref", "HEAD"]).map(|s| format!("空树 · {}", s.trim()))
        })
}

/// Reads the unified diff patch for `(root, group, path)` with strict worktree confinement.
pub fn git_patch(root: &str, group: GitGroup, path: &str) -> Result<UnifiedDiffFile, String> {
    if !is_safe_relative_git_path(path) {
        return Err("无效的相对路径".to_owned());
    }
    let raw = if group == GitGroup::Untracked {
        if run_git(
            root,
            &[
                "ls-files",
                "--others",
                "--exclude-standard",
                "-z",
                "--",
                path,
            ],
        )?
        .trim_end_matches('\0')
            != path
        {
            return Err("文件已移出未跟踪分组".to_owned());
        }
        let full = Path::new(root).join(path);
        let meta = full.symlink_metadata().map_err(|e| e.to_string())?;
        if !meta.is_file()
            || meta.len() > 2 * 1024 * 1024
            || !full
                .canonicalize()
                .map_err(|e| e.to_string())?
                .starts_with(Path::new(root).canonicalize().map_err(|e| e.to_string())?)
        {
            return Err("仅预览工作树内不超过 2 MiB 的普通文本文件".to_owned());
        }
        let text = std::fs::read_to_string(full).map_err(|e| e.to_string())?;
        if text.contains('\0') {
            return Err("二进制文件无法按行预览".to_owned());
        }
        let mut raw = format!("@@ -0,0 +1,{} @@\n", text.lines().count());
        for line in text.lines() {
            raw.push('+');
            raw.push_str(line);
            raw.push('\n');
        }
        raw
    } else {
        let mut args = vec![
            "diff",
            "--no-color",
            "--no-ext-diff",
            "--no-textconv",
            "--no-renames",
            "--unified=3",
        ];
        match group {
            GitGroup::Staged => args.push("--cached"),
            GitGroup::Conflict => args.push("--ours"),
            GitGroup::Unstaged | GitGroup::Untracked => {}
        }
        args.extend(["--", path]);
        let output = run_git(root, &args)?;
        let start = output
            .match_indices("@@ ")
            .find(|(i, _)| *i == 0 || output.as_bytes()[i - 1] == b'\n')
            .map(|(i, _)| i)
            .ok_or("没有可显示的文本差异，请刷新状态")?;
        output[start..].to_owned()
    };
    Ok(UnifiedDiffFile::from_unified_diff(path, &raw, false))
}

/// Captures a complete worktree Git status snapshot plus optional selected file patch.
pub fn git_snapshot(dir: &str, selected: Option<&GitRow>) -> Result<GitSnapshot, String> {
    let root = run_git(dir, &["rev-parse", "--show-toplevel"])?
        .trim_end_matches(['\n', '\r'])
        .to_owned();
    let base = git_base(&root)?;
    let rows = parse_git_status(&run_git(
        &root,
        &[
            "status",
            "--porcelain=v1",
            "-z",
            "--no-renames",
            "--untracked-files=all",
        ],
    )?)?;
    let patch = selected.map(|row| {
        if rows
            .iter()
            .any(|r| r.group == row.group && r.path == row.path)
        {
            git_patch(&root, row.group, &row.path)
        } else {
            Err("文件状态已改变，请返回列表".to_owned())
        }
    });
    Ok(GitSnapshot {
        root,
        base,
        rows,
        selected_row: selected.cloned(),
        patch,
    })
}

/// Line-level Worktree Diff annotation anchor wire-compatible with GPUI `workbench-diff-v1|`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DiffAnchor {
    pub thread: String,
    pub root: String,
    pub path: String,
    pub base: String,
    pub group: GitGroup,
    pub old: bool,
    pub number: u32,
    pub original: String,
    pub stale: bool,
}

impl DiffAnchor {
    /// Human-readable short anchor header embedded in the quoted excerpt.
    pub fn label(&self) -> String {
        format!(
            "{} · {} {} · {} · {}",
            self.path,
            if self.old { "旧" } else { "新" },
            self.number,
            self.group.label(),
            self.base.chars().take(10).collect::<String>()
        )
    }

    /// Serializes this anchor into a [`DraftAnnotation`] carrying `workbench-diff-v1|...`.
    pub fn annotation(&self, id: String, note: String) -> DraftAnnotation {
        let escape = |s: &str| s.replace('%', "%25").replace('|', "%7C");
        let target = format!(
            "{DIFF_ANNOTATION_TARGET_PREFIX}{}|{}|{}|{}|{}|{}|{}|{}",
            escape(&self.thread),
            escape(&self.root),
            escape(&self.path),
            escape(&self.base),
            self.group.label(),
            self.old,
            self.number,
            self.stale
        );
        let label = self.label();
        let quote = format!("{label}\n{}", self.original);
        DraftAnnotation::new(id, target, label.len() + 1..quote.len(), quote, note)
    }

    /// Parses a [`DraftAnnotation`] back into a structured [`DiffAnchor`].
    pub fn decode(ann: &DraftAnnotation) -> Option<Self> {
        let mut parts = ann
            .target_item_id
            .strip_prefix(DIFF_ANNOTATION_TARGET_PREFIX)?
            .split('|');
        let unescape = |s: &str| s.replace("%7C", "|").replace("%25", "%");
        let thread = unescape(parts.next()?);
        let root = unescape(parts.next()?);
        let path = unescape(parts.next()?);
        let base = unescape(parts.next()?);
        let kind = parts.next()?;
        let group = GitGroup::ALL.into_iter().find(|g| g.label() == kind)?;
        let old = parts.next()?.parse().ok()?;
        let number = parts.next()?.parse().ok()?;
        let stale = parts.next()?.parse().ok()?;
        if parts.next().is_some() || number == 0 {
            return None;
        }
        let original = ann.quote.get(ann.primary_range())?.to_owned();
        Some(Self {
            thread,
            root,
            path,
            base,
            group,
            old,
            number,
            original,
            stale,
        })
    }

    /// Resolves this anchor against the live Git worktree on disk (same `root`, `group`, `path`,
    /// `old`/`new` side, and line `number`).
    pub fn current_on_disk(&self) -> Result<Option<Self>, String> {
        let base = git_base(&self.root)?;
        let patch = git_patch(&self.root, self.group, &self.path)?;
        let line = patch
            .hunks
            .iter()
            .flat_map(|h| &h.lines)
            .find(|l| (if self.old { l.old_line } else { l.new_line }) == Some(self.number));
        Ok(line.map(|l| Self {
            base,
            original: l.content.clone(),
            stale: false,
            ..self.clone()
        }))
    }

    /// Latches `stale = true` in the encoded annotation target ID.
    pub fn mark_stale(&mut self, ann: &mut DraftAnnotation) {
        self.stale = true;
        ann.target_item_id = self.annotation(String::new(), String::new()).target_item_id;
    }

    /// Explicitly rebinds a stale annotation to this fresh anchor snapshot.
    pub fn rebind(&self, ann: &mut DraftAnnotation) {
        let mut next = self.clone();
        next.stale = false;
        *ann = next.annotation(ann.id.clone(), ann.note.clone());
    }
}

/// Fast synchronous owner/staleness guard suitable for UI render paths (never runs Git on paint).
pub fn is_blocked_diff_target(ann: &DraftAnnotation, draft_owner_key: Option<&str>) -> bool {
    ann.target_item_id
        .starts_with(DIFF_ANNOTATION_TARGET_PREFIX)
        && DiffAnchor::decode(ann)
            .is_none_or(|a| a.stale || draft_owner_key != Some(a.thread.as_str()))
}

/// Result of verifying a single [`DiffAnchor`] against disk/Git.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DiffAnchorCheckResult {
    /// `root`, `path`, `group`, `old/new` line number, `base`, and `original` all matched exactly.
    Matched,
    /// Anchor no longer matches live Git diff; carries optional current line candidate for rebind.
    Stale { current: Option<DiffAnchor> },
    /// Worktree/Git is unreadable or inaccessible (fail-closed `Blocked`).
    Blocked { reason: String },
}

/// Abstraction over live Git disk verification so production uses real Git while tests can inject
/// deterministic verifiers (sync or deferred async).
pub trait DiffAnchorVerifier: Send + Sync {
    fn verify_anchor(&self, anchor: &DiffAnchor) -> DiffAnchorCheckResult;
}

/// Production disk verifier querying real `git_base` and `git_patch` off the UI thread.
pub struct GitDiskDiffVerifier;

impl DiffAnchorVerifier for GitDiskDiffVerifier {
    fn verify_anchor(&self, anchor: &DiffAnchor) -> DiffAnchorCheckResult {
        if anchor.root.trim().is_empty() || !is_safe_relative_git_path(&anchor.path) {
            return DiffAnchorCheckResult::Blocked {
                reason: format!("Diff 批注路径或根目录无效：{}", anchor.path),
            };
        }
        let base = match git_base(&anchor.root) {
            Ok(b) => b,
            Err(err) => {
                return DiffAnchorCheckResult::Blocked {
                    reason: format!("无法读取工作区 Git 基线（{}）：{err}", anchor.root),
                };
            }
        };
        let patch = match git_patch(&anchor.root, anchor.group, &anchor.path) {
            Ok(p) => p,
            Err(err) => {
                if err.contains("没有可显示的文本差异")
                    || err.contains("文件已移出未跟踪分组")
                    || err.contains("文件状态已改变")
                {
                    return DiffAnchorCheckResult::Stale { current: None };
                }
                return DiffAnchorCheckResult::Blocked {
                    reason: format!("读取 Diff 补丁失败（{}）：{err}", anchor.path),
                };
            }
        };
        let found =
            patch.hunks.iter().flat_map(|h| &h.lines).find(|l| {
                (if anchor.old { l.old_line } else { l.new_line }) == Some(anchor.number)
            });
        let Some(line) = found else {
            return DiffAnchorCheckResult::Stale { current: None };
        };
        let current = DiffAnchor {
            base,
            original: line.content.clone(),
            stale: false,
            ..anchor.clone()
        };
        if current == *anchor {
            DiffAnchorCheckResult::Matched
        } else {
            DiffAnchorCheckResult::Stale {
                current: Some(current),
            }
        }
    }
}

/// Batch verification output for one `(draft_key, draft_version, request_id)` snapshot.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiffPreflightBatchResult {
    pub outcome: PreflightReviewOutcome,
    /// Optional rebind candidates keyed by `(thread_id, annotation_id)` for stale anchors.
    pub rebind_candidates: BTreeMap<(String, String), Option<DiffAnchor>>,
    /// All annotation IDs confirmed stale for the target thread in this verification pass.
    pub stale_annotation_ids: Vec<String>,
}

/// Distinguishes concurrent live-draft vs immutable queued-item preflight tracks (`P1-01`).
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct PreflightTrackKey {
    pub draft_key: String,
    pub queue_item_id: Option<String>,
}

impl PreflightTrackKey {
    pub fn live(draft_key: impl Into<String>) -> Self {
        Self {
            draft_key: draft_key.into(),
            queue_item_id: None,
        }
    }

    pub fn for_request(draft_key: impl Into<String>, queue_item_id: Option<String>) -> Self {
        Self {
            draft_key: draft_key.into(),
            queue_item_id,
        }
    }
}

/// Content-addressed verified preflight cache key so `bridge/dispatch.rs` second-pass checks
/// hit verified queued/live entries reliably without cross-item overwrite (`P1-01`).
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
struct CachedPreflightKey {
    draft_key: String,
    draft_version: u64,
    fingerprint: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct CachedPreflightEntry {
    git_epoch: u64,
    verified_at: Instant,
    is_queued: bool,
    result: DiffPreflightBatchResult,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct InFlightPreflightEntry {
    request_id: u64,
    git_epoch: u64,
    queue_item_id: Option<String>,
}

/// Pure in-memory lexical path normalization for UI-thread hot paths (`P2-2`: zero filesystem
/// syscalls such as `std::fs::canonicalize`).
///
/// Strips Windows verbatim prefixes (`\\?\`, `\\?\UNC\`), normalizes separators to `/`, folds `.`
/// and `..` segments, and applies ASCII lowercase folding on Windows.
pub(crate) fn normalize_root_lexical(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.contains('\0') {
        return None;
    }

    let stripped = strip_windows_verbatim_prefix(PathBuf::from(trimmed));
    let mut s = stripped.to_string_lossy().replace('\\', "/");
    if let Some(unc_rest) = s
        .strip_prefix("//?/UNC/")
        .or_else(|| s.strip_prefix("//?/unc/"))
    {
        s = format!("//{unc_rest}");
    } else if let Some(verb_rest) = s.strip_prefix("//?/") {
        s = verb_rest.to_owned();
    }

    let (prefix, rest, is_absolute) = if let Some(after_unc) = s.strip_prefix("//") {
        let mut parts = after_unc.splitn(3, '/');
        let host = parts.next().filter(|p| !p.is_empty())?;
        let share = parts.next().filter(|p| !p.is_empty())?;
        let tail = parts.next().unwrap_or("");
        (format!("//{host}/{share}/"), tail, true)
    } else if s.as_bytes().len() >= 2
        && s.as_bytes()[0].is_ascii_alphabetic()
        && s.as_bytes()[1] == b':'
    {
        let drive = &s[..2];
        let after_colon = &s[2..];
        let tail = after_colon.strip_prefix('/').unwrap_or(after_colon);
        (format!("{drive}/"), tail, true)
    } else if let Some(tail) = s.strip_prefix('/') {
        ("/".to_owned(), tail, true)
    } else {
        (String::new(), s.as_str(), false)
    };

    let mut stack: Vec<&str> = Vec::new();
    for seg in rest.split('/') {
        match seg {
            "" | "." => {}
            ".." => {
                if stack.pop().is_none() && !is_absolute {
                    return None;
                }
            }
            normal => stack.push(normal),
        }
    }

    let mut norm = if stack.is_empty() {
        if prefix.is_empty() {
            return None;
        }
        prefix
    } else {
        format!("{prefix}{}", stack.join("/"))
    };
    while norm.len() > 1
        && norm.ends_with('/')
        && !norm.ends_with(":/")
        && !(norm.starts_with("//") && norm.matches('/').count() <= 4)
    {
        norm.pop();
    }
    if cfg!(windows) {
        norm = norm.to_ascii_lowercase();
    }
    Some(norm)
}

/// Returns `true` strictly when `child` is a proper subdirectory inside `parent` (NEVER equal,
/// NEVER reversed, NEVER sibling prefix like `/repo` vs `/repo-other`).
fn normalized_path_is_strict_child_of(child: &str, parent: &str) -> bool {
    if child == parent {
        return false;
    }
    if parent.ends_with('/') {
        child.starts_with(parent) && child.len() > parent.len()
    } else {
        child
            .strip_prefix(parent)
            .is_some_and(|rest| rest.starts_with('/') && rest.len() > 1)
    }
}

/// Resolves the single authoritative trusted local root for `thread_id` directly from `model`
/// (`P2-1`, `N07`):
/// - When the thread is bound to a worktree (`thread_worktree_for`), that worktree root is the
///   SOLE authoritative root (the pre-migration workspace root is NEVER accepted alongside it).
/// - Otherwise falls back to the thread's bound `WorkspaceProject.path`.
/// - Returns `None` when neither exists or the path is blank (handled fail-closed!).
pub(crate) fn resolve_authoritative_worktree_root_from_model(
    model: &WorkbenchStore,
    thread_id: &str,
) -> Option<String> {
    if let Some(wt) = model.thread_worktree_for(thread_id) {
        let trimmed = wt.path.trim();
        return (!trimmed.is_empty()).then(|| trimmed.to_owned());
    }
    let thread = model
        .threads
        .iter()
        .find(|t| t.id == thread_id)
        .or_else(|| {
            model
                .viewing_archived_thread
                .as_ref()
                .filter(|t| t.id == thread_id)
        })?;
    let ws = model
        .workspaces
        .iter()
        .find(|w| w.id == thread.workspace_id)?;
    let trimmed = ws.path.trim();
    (!trimmed.is_empty()).then(|| trimmed.to_owned())
}

/// Resolves the single authoritative trusted local root for `thread_id` (`P2-1`, `N07`).
pub(crate) fn resolve_authoritative_worktree_root(ui: &UiStore, thread_id: &str) -> Option<String> {
    let model = ui.model.borrow();
    resolve_authoritative_worktree_root_from_model(&model, thread_id)
}

/// Pure lexical root containment check (`P2-1`, `P2-2`, `N07`):
/// - Fail-closed when `authoritative_root` is `None`;
/// - Allows ONLY `anchor_root == authoritative_root` OR `anchor_root` strictly inside
///   `authoritative_root` (NEVER allows ancestor roots like `D:/` or parent directories!).
pub(crate) fn anchor_root_matches_authoritative_root(
    anchor_root: &str,
    authoritative_root: Option<&str>,
) -> bool {
    let Some(auth) = authoritative_root else {
        return false;
    };
    let (Some(norm_anchor), Some(norm_auth)) = (
        normalize_root_lexical(anchor_root),
        normalize_root_lexical(auth),
    ) else {
        return false;
    };
    norm_anchor == norm_auth || normalized_path_is_strict_child_of(&norm_anchor, &norm_auth)
}

/// Background-only disk canonicalization check (`P2-2`, `N07`): call exclusively inside `blocking`
/// tasks to catch symlink escapes on disk without ever touching the filesystem on the UI thread.
///
/// Strictly fail-closed (`N07`): returns `false` whenever either path cannot be canonicalized on
/// disk (never falls back to lexical approval on `std::fs::canonicalize` errors!).
pub(crate) fn verify_anchor_root_disk_canonical_blocking(
    anchor_root: &str,
    authoritative_root: &str,
) -> bool {
    if !anchor_root_matches_authoritative_root(anchor_root, Some(authoritative_root)) {
        return false;
    }
    let (Ok(canon_anchor), Ok(canon_auth)) = (
        std::fs::canonicalize(anchor_root),
        std::fs::canonicalize(authoritative_root),
    ) else {
        return false;
    };
    let anchor_str = strip_windows_verbatim_prefix(canon_anchor)
        .to_string_lossy()
        .into_owned();
    let auth_str = strip_windows_verbatim_prefix(canon_auth)
        .to_string_lossy()
        .into_owned();
    anchor_root_matches_authoritative_root(&anchor_str, Some(&auth_str))
}

/// Execution mode for [`DiffPreflightReviewer`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DiffPreflightExecutionMode {
    /// Production mode: returns `Loading { request_id }` and runs `verifier` asynchronously.
    Async,
    /// Immediate mode: runs `verifier` synchronously inside `review_before_submit`.
    Sync,
}

/// Independent `PREFLIGHT_SLOT_DIFF_ANNOTATIONS` coordinator that remains alive even when the
/// right inspector panel is closed (`WO-211`, R2 §四).
pub struct DiffPreflightCoordinator {
    verifier: std::sync::Arc<dyn DiffAnchorVerifier>,
    mode: RefCell<DiffPreflightExecutionMode>,
    /// Stable long-lived NSH Owner used to spawn async verification tasks (`P1-08`).
    task_owner: RefCell<Option<Owner>>,
    /// Monotonic workspace/Git epoch incremented on Git refresh, `TurnChangesUpdated`, or
    /// workspace switches so cached `Ready` outcomes NEVER survive workspace mutations.
    git_epoch: Cell<u64>,
    /// Latest known `(draft_version, request_id)` per `(draft_key, queue_item_id)` to reject
    /// delayed older results without letting live-draft and queued-item tracks clobber each other.
    latest_version_by_draft: RefCell<BTreeMap<PreflightTrackKey, (u64, u64)>>,
    in_flight: RefCell<BTreeMap<PreflightTrackKey, InFlightPreflightEntry>>,
    cached: RefCell<BTreeMap<CachedPreflightKey, CachedPreflightEntry>>,
    /// Rebind candidates keyed strictly by `(thread_id, annotation_id)` (`P2-4`).
    pub rebind_candidates: RefCell<BTreeMap<(String, String), Option<DiffAnchor>>>,
    /// Annotations observed stale per `thread_id` so UI reflects stale badges immediately even
    /// prior to `DraftSaved` round-trip (`P1-3`).
    pub observed_stale_ids: RefCell<BTreeMap<String, BTreeSet<String>>>,
    /// Optional UI wake hook invoked after async verification updates candidates/stale state.
    on_state_updated: RefCell<Option<Rc<dyn Fn()>>>,
}

impl Default for DiffPreflightCoordinator {
    fn default() -> Self {
        Self::new(
            std::sync::Arc::new(GitDiskDiffVerifier),
            DiffPreflightExecutionMode::Async,
        )
    }
}

impl DiffPreflightCoordinator {
    pub fn new(
        verifier: std::sync::Arc<dyn DiffAnchorVerifier>,
        mode: DiffPreflightExecutionMode,
    ) -> Self {
        Self {
            verifier,
            mode: RefCell::new(mode),
            task_owner: RefCell::new(None),
            git_epoch: Cell::new(0),
            latest_version_by_draft: RefCell::new(BTreeMap::new()),
            in_flight: RefCell::new(BTreeMap::new()),
            cached: RefCell::new(BTreeMap::new()),
            rebind_candidates: RefCell::new(BTreeMap::new()),
            observed_stale_ids: RefCell::new(BTreeMap::new()),
            on_state_updated: RefCell::new(None),
        }
    }

    pub fn set_task_owner(&self, owner: Owner) {
        *self.task_owner.borrow_mut() = Some(owner);
    }

    pub fn set_on_state_updated(&self, hook: impl Fn() + 'static) {
        *self.on_state_updated.borrow_mut() = Some(Rc::new(hook));
    }

    fn notify_ui_updated(&self) {
        let cb = self.on_state_updated.borrow().clone();
        if let Some(cb) = cb {
            cb();
        }
    }

    pub fn verifier(&self) -> std::sync::Arc<dyn DiffAnchorVerifier> {
        std::sync::Arc::clone(&self.verifier)
    }

    pub fn current_git_epoch(&self) -> u64 {
        self.git_epoch.get()
    }

    /// Advances the Git/workspace epoch and clears all cached preflight entries so subsequent
    /// sends must re-verify against the latest worktree state (`P1-2`, `P2-08`).
    pub fn bump_git_epoch(&self) -> u64 {
        let next = self.git_epoch.get().saturating_add(1);
        self.git_epoch.set(next);
        self.in_flight.borrow_mut().clear();
        self.cached.borrow_mut().clear();
        next
    }

    /// Computes a deterministic fingerprint over all Diff annotations in a preflight request.
    pub fn annotations_fingerprint(annotations: &[DraftAnnotation]) -> String {
        let mut buf = String::new();
        for ann in annotations {
            if !ann
                .target_item_id
                .starts_with(DIFF_ANNOTATION_TARGET_PREFIX)
            {
                continue;
            }
            buf.push_str(&ann.id);
            buf.push('\u{1f}');
            buf.push_str(&ann.target_item_id);
            buf.push('\u{1f}');
            buf.push_str(&ann.source_start.to_string());
            buf.push(':');
            buf.push_str(&ann.source_end.to_string());
            buf.push('\u{1f}');
            buf.push_str(&ann.quote);
            buf.push('\u{1e}');
        }
        buf
    }

    /// Invalidates cached/in-flight LIVE-draft preflight verification for `draft_key` while
    /// preserving:
    /// - `observed_stale_ids` and `rebind_candidates` (`P1-3`), AND
    /// - immutable queued-item in-flight/cached entries for `draft_key` (`P1-01`).
    pub fn invalidate_draft(&self, draft_key: &str) {
        let live_key = PreflightTrackKey::live(draft_key);
        self.in_flight.borrow_mut().remove(&live_key);
        self.cached
            .borrow_mut()
            .retain(|k, entry| !(k.draft_key == draft_key && !entry.is_queued));
    }

    /// Explicitly clears all thread-scoped stale observations and rebind candidates (used on
    /// full reset/cleanup, NOT on routine `DraftSaved` acknowledgements).
    pub fn clear_thread_observations(&self, thread_id: &str) {
        self.rebind_candidates
            .borrow_mut()
            .retain(|(tid, _), _| tid != thread_id);
        self.observed_stale_ids.borrow_mut().remove(thread_id);
    }

    /// Removes one rebind/stale entry when a user rebinds or deletes an annotation.
    pub fn clear_annotation_state(&self, thread_id: &str, annotation_id: &str) {
        self.rebind_candidates
            .borrow_mut()
            .remove(&(thread_id.to_owned(), annotation_id.to_owned()));
        if let Some(set) = self.observed_stale_ids.borrow_mut().get_mut(thread_id) {
            set.remove(annotation_id);
        }
    }

    /// Clears all cached/in-flight state and rebind candidates.
    pub fn clear_all(&self) {
        let _ = self.bump_git_epoch();
        self.rebind_candidates.borrow_mut().clear();
        self.observed_stale_ids.borrow_mut().clear();
    }

    pub fn rebind_candidate(&self, thread_id: &str, annotation_id: &str) -> Option<DiffAnchor> {
        self.rebind_candidates
            .borrow()
            .get(&(thread_id.to_owned(), annotation_id.to_owned()))
            .and_then(Option::as_ref)
            .cloned()
    }

    pub fn is_observed_stale(&self, thread_id: &str, annotation_id: &str) -> bool {
        self.observed_stale_ids
            .borrow()
            .get(thread_id)
            .is_some_and(|set| set.contains(annotation_id))
    }

    /// Records live stale & rebind observation for `(thread_id, annotation_id)`.
    pub fn record_observed_stale(
        &self,
        thread_id: &str,
        annotation_id: &str,
        candidate: Option<DiffAnchor>,
    ) {
        self.observed_stale_ids
            .borrow_mut()
            .entry(thread_id.to_owned())
            .or_default()
            .insert(annotation_id.to_owned());
        self.rebind_candidates
            .borrow_mut()
            .insert((thread_id.to_owned(), annotation_id.to_owned()), candidate);
    }

    /// Performs pure synchronous validation of Diff annotations' structure and ownership.
    ///
    /// IMPORTANT (`P2-1` / `P1-3`): Latched `anchor.stale == true` entries are NOT short-circuited
    /// here—they are returned alongside fresh entries so `evaluate_anchors` checks EVERY anchor
    /// for higher-priority `Blocked` failures, collects ALL stale IDs, and populates fresh
    /// `rebind_candidates` for latched stale annotations too.
    pub fn validate_structural(
        request: &PreflightReviewRequest,
    ) -> Result<Vec<(String, DiffAnchor)>, PreflightReviewOutcome> {
        let diff_anns: Vec<&DraftAnnotation> = request
            .annotations
            .iter()
            .filter(|a| a.target_item_id.starts_with(DIFF_ANNOTATION_TARGET_PREFIX))
            .collect();
        if diff_anns.is_empty() {
            return Ok(Vec::new());
        }
        if request.host_id.is_some() {
            return Err(PreflightReviewOutcome::Blocked {
                reason: "远端会话不支持携带本机工作区 Diff 批注发送，请先移除 Diff 批注".to_owned(),
            });
        }

        let expected_thread = request
            .thread_id
            .as_deref()
            .filter(|s| !s.trim().is_empty())
            .or_else(|| {
                (!request.draft_key.trim().is_empty()).then_some(request.draft_key.as_str())
            });

        let mut decoded = Vec::with_capacity(diff_anns.len());
        for ann in diff_anns {
            let Some(anchor) = DiffAnchor::decode(ann) else {
                return Err(PreflightReviewOutcome::Blocked {
                    reason: format!(
                        "Diff 批注（{}）锚点格式已损坏，已阻止发送并保留草稿",
                        ann.id
                    ),
                });
            };
            if expected_thread != Some(anchor.thread.as_str()) {
                return Err(PreflightReviewOutcome::Blocked {
                    reason: format!(
                        "Diff 批注（{}）归属会话（{}）与当前发送目标不匹配，已阻止发送",
                        ann.id, anchor.thread
                    ),
                });
            }
            decoded.push((ann.id.clone(), anchor));
        }

        Ok(decoded)
    }

    /// Validates structural soundness, thread ownership, AND rebinds/checks each anchor's
    /// encoded `root` against the active thread's single authoritative local workspace/worktree
    /// root using pure in-memory lexical normalization (`P2-08`, `P2-1`, `P2-2`: fail-closed on
    /// missing root, zero filesystem syscalls on UI thread).
    pub fn validate_structural_with_store(
        ui: &UiStore,
        request: &PreflightReviewRequest,
    ) -> Result<Vec<(String, DiffAnchor)>, PreflightReviewOutcome> {
        let decoded = Self::validate_structural(request)?;
        if decoded.is_empty() {
            return Ok(decoded);
        }
        let expected_thread = request
            .thread_id
            .as_deref()
            .filter(|s| !s.trim().is_empty())
            .or_else(|| {
                (!request.draft_key.trim().is_empty()).then_some(request.draft_key.as_str())
            });
        let authoritative_root =
            expected_thread.and_then(|tid| resolve_authoritative_worktree_root(ui, tid));
        if authoritative_root.is_none() {
            return Err(PreflightReviewOutcome::Blocked {
                reason: "当前会话未绑定有效的本地工作区根，无法校验 Diff 批注，请绑定工作区或移除批注后再发送".to_owned(),
            });
        }
        for (ann_id, anchor) in &decoded {
            if !anchor_root_matches_authoritative_root(&anchor.root, authoritative_root.as_deref())
            {
                return Err(PreflightReviewOutcome::Blocked {
                    reason: format!(
                        "Diff 批注（{ann_id}）记录的工作区根（{}）与当前可信工作区根不匹配，请重新绑定或移除后再发送",
                        anchor.root
                    ),
                });
            }
        }
        Ok(decoded)
    }

    /// Runs `verifier` across all decoded `(annotation_id, DiffAnchor)` pairs and aggregates
    /// strictly with priority `Blocked > StaleLocked (all mismatched IDs) > Ready` (`P2-1`).
    ///
    /// Even when an anchor is already latched `stale == true`, we still probe `verifier` with a
    /// non-stale clone to detect `Blocked` repositories and obtain a fresh `rebind` candidate
    /// while NEVER clearing the latched stale status.
    pub fn evaluate_anchors(
        verifier: &dyn DiffAnchorVerifier,
        request_id: u64,
        decoded: &[(String, DiffAnchor)],
    ) -> DiffPreflightBatchResult {
        let mut stale_ids = Vec::new();
        let mut stale_paths = Vec::new();
        let mut blocked_reasons = Vec::new();
        let mut rebind_candidates = BTreeMap::new();

        for (ann_id, anchor) in decoded {
            if anchor.stale {
                let probe = DiffAnchor {
                    stale: false,
                    ..anchor.clone()
                };
                match verifier.verify_anchor(&probe) {
                    DiffAnchorCheckResult::Blocked { reason } => {
                        if !blocked_reasons.contains(&reason) {
                            blocked_reasons.push(reason);
                        }
                    }
                    DiffAnchorCheckResult::Matched => {
                        if !stale_ids.contains(ann_id) {
                            stale_ids.push(ann_id.clone());
                        }
                        if !stale_paths.contains(&anchor.path) {
                            stale_paths.push(anchor.path.clone());
                        }
                        rebind_candidates
                            .insert((anchor.thread.clone(), ann_id.clone()), Some(probe));
                    }
                    DiffAnchorCheckResult::Stale { current } => {
                        if !stale_ids.contains(ann_id) {
                            stale_ids.push(ann_id.clone());
                        }
                        if !stale_paths.contains(&anchor.path) {
                            stale_paths.push(anchor.path.clone());
                        }
                        rebind_candidates.insert((anchor.thread.clone(), ann_id.clone()), current);
                    }
                }
                continue;
            }

            match verifier.verify_anchor(anchor) {
                DiffAnchorCheckResult::Matched => {}
                DiffAnchorCheckResult::Stale { current } => {
                    if !stale_ids.contains(ann_id) {
                        stale_ids.push(ann_id.clone());
                    }
                    if !stale_paths.contains(&anchor.path) {
                        stale_paths.push(anchor.path.clone());
                    }
                    rebind_candidates.insert((anchor.thread.clone(), ann_id.clone()), current);
                }
                DiffAnchorCheckResult::Blocked { reason } => {
                    if !blocked_reasons.contains(&reason) {
                        blocked_reasons.push(reason);
                    }
                }
            }
        }

        let outcome = if !blocked_reasons.is_empty() {
            PreflightReviewOutcome::Blocked {
                reason: blocked_reasons.join("；"),
            }
        } else if !stale_ids.is_empty() {
            PreflightReviewOutcome::StaleLocked {
                request_id,
                stale_annotation_ids: stale_ids.clone(),
                reason: format!(
                    "{} 条 Diff 批注与当前工作区差异不再匹配（{}），请重新绑定或移除后再发送",
                    stale_ids.len(),
                    stale_paths.join("、")
                ),
            }
        } else {
            PreflightReviewOutcome::Ready
        };

        DiffPreflightBatchResult {
            outcome,
            rebind_candidates,
            stale_annotation_ids: stale_ids,
        }
    }

    fn apply_batch_observations(&self, thread_key: &str, batch_result: &DiffPreflightBatchResult) {
        {
            let mut rebinds = self.rebind_candidates.borrow_mut();
            rebinds.retain(|(tid, _), _| tid != thread_key);
            for (k, cand) in &batch_result.rebind_candidates {
                rebinds.insert(k.clone(), cand.clone());
            }
        }
        {
            let mut stale_map = self.observed_stale_ids.borrow_mut();
            if batch_result.stale_annotation_ids.is_empty() {
                stale_map.remove(thread_key);
            } else {
                let set = stale_map.entry(thread_key.to_owned()).or_default();
                set.clear();
                for id in &batch_result.stale_annotation_ids {
                    set.insert(id.clone());
                }
            }
        }
    }

    /// Commits a completed async verification result ONLY if `(draft_version, request_id,
    /// git_epoch)` still matches the latest active request for `draft_key` AND the live draft in
    /// `ui` has not moved to a newer version (`R2 §四`: older version NEVER unlocks newer draft!).
    pub fn complete_async_verification(
        &self,
        ui: &UiStore,
        request_id: u64,
        draft_key: &str,
        draft_version: u64,
        fingerprint: String,
        batch_result: DiffPreflightBatchResult,
    ) -> bool {
        self.complete_async_verification_at(
            ui,
            request_id,
            draft_key,
            draft_version,
            self.git_epoch.get(),
            fingerprint,
            batch_result,
        )
    }

    fn remove_matching_in_flight(&self, track_key: &PreflightTrackKey, request_id: u64) -> bool {
        let mut in_flight = self.in_flight.borrow_mut();
        if in_flight
            .get(track_key)
            .is_some_and(|e| e.request_id == request_id)
        {
            in_flight.remove(track_key);
            true
        } else {
            false
        }
    }

    fn resolve_queue_item_id_for_completion(
        &self,
        ui: &UiStore,
        request_id: u64,
        draft_key: &str,
    ) -> Option<String> {
        if let Some(ctx) = ui.preflight_context(request_id) {
            return ctx.queue_item_id;
        }
        self.in_flight
            .borrow()
            .iter()
            .find_map(|(track, entry)| {
                (track.draft_key == draft_key && entry.request_id == request_id)
                    .then(|| entry.queue_item_id.clone())
            })
            .flatten()
    }

    fn request_still_matches_live_or_queue(
        ui: &UiStore,
        request_id: u64,
        draft_key: &str,
        draft_version: u64,
        queue_item_id: Option<&str>,
        fingerprint: &str,
    ) -> bool {
        if let Some(qid) = queue_item_id {
            // P1-01: Immutable queued item — NEVER compare against the cleared live composer draft!
            ui.preflight_context(request_id).is_some_and(|ctx| {
                ctx.draft_key == draft_key
                    && ctx.draft_version == draft_version
                    && ctx.queue_item_id.as_deref() == Some(qid)
                    && ctx.annotations_fingerprint == fingerprint
            })
        } else {
            // Live draft — verify live draft version & Diff annotations fingerprint haven't drifted.
            let owner_opt = (!draft_key.is_empty()).then_some(draft_key);
            let live_payload = ui.model.borrow().draft_payload_for(owner_opt);
            if live_payload.version != draft_version
                || Self::annotations_fingerprint(&live_payload.annotations) != fingerprint
            {
                return false;
            }
            if let Some(ctx) = ui.preflight_context(request_id) {
                ctx.draft_key == draft_key
                    && ctx.draft_version == draft_version
                    && ctx.queue_item_id.is_none()
                    && ctx.annotations_fingerprint == fingerprint
            } else {
                true
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub fn complete_async_verification_at(
        &self,
        ui: &UiStore,
        request_id: u64,
        draft_key: &str,
        draft_version: u64,
        started_git_epoch: u64,
        fingerprint: String,
        batch_result: DiffPreflightBatchResult,
    ) -> bool {
        let queue_item_id = self.resolve_queue_item_id_for_completion(ui, request_id, draft_key);
        self.complete_async_verification_for(
            ui,
            request_id,
            draft_key,
            draft_version,
            queue_item_id,
            started_git_epoch,
            fingerprint,
            batch_result,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub fn complete_async_verification_for(
        &self,
        ui: &UiStore,
        request_id: u64,
        draft_key: &str,
        draft_version: u64,
        queue_item_id: Option<String>,
        started_git_epoch: u64,
        fingerprint: String,
        batch_result: DiffPreflightBatchResult,
    ) -> bool {
        let track_key = PreflightTrackKey::for_request(draft_key, queue_item_id.clone());

        // 0. Check watermark for this exact `(draft_key, queue_item_id)` track.
        let version_is_latest = self
            .latest_version_by_draft
            .borrow()
            .get(&track_key)
            .is_some_and(|&(latest_ver, latest_req)| {
                latest_ver == draft_version && latest_req == request_id
            });
        if !version_is_latest {
            let _ = self.remove_matching_in_flight(&track_key, request_id);
            return false;
        }

        // 1. P2-08: Reject caching if workspace/Git epoch moved while background check ran,
        //    AND if the waiting request is still live/queued, emit a revalidation notice so
        //    `208` re-runs verification against the new epoch instead of stalling in `Loading`!
        if self.git_epoch.get() != started_git_epoch {
            let _ = self.remove_matching_in_flight(&track_key, request_id);
            if Self::request_still_matches_live_or_queue(
                ui,
                request_id,
                draft_key,
                draft_version,
                queue_item_id.as_deref(),
                &fingerprint,
            ) {
                self.notify_ui_updated();
                let notice = PreflightRevalidateNotice {
                    request_id,
                    draft_key: draft_key.to_owned(),
                    draft_version,
                    source_slot: PREFLIGHT_SLOT_DIFF_ANNOTATIONS,
                };
                ui.preflight_revalidate.notify(ui, &notice);
            }
            return false;
        }

        // 2. P1-01: Verify either immutable queue-item context OR live draft payload.
        if !Self::request_still_matches_live_or_queue(
            ui,
            request_id,
            draft_key,
            draft_version,
            queue_item_id.as_deref(),
            &fingerprint,
        ) {
            let _ = self.remove_matching_in_flight(&track_key, request_id);
            return false;
        }

        // 3. Clear matching in-flight slot, store verified cache & thread-scoped rebind candidates.
        let _ = self.remove_matching_in_flight(&track_key, request_id);
        self.apply_batch_observations(draft_key, &batch_result);
        let cache_key = CachedPreflightKey {
            draft_key: draft_key.to_owned(),
            draft_version,
            fingerprint,
        };
        self.cached.borrow_mut().insert(
            cache_key,
            CachedPreflightEntry {
                git_epoch: started_git_epoch,
                verified_at: Instant::now(),
                is_queued: queue_item_id.is_some(),
                result: batch_result,
            },
        );
        let _ = self.prune_bounded_state(ui);
        self.notify_ui_updated();

        // 4. Emit `PreflightRevalidateNotice` to `208` so pending send re-evaluates cleanly.
        let notice = PreflightRevalidateNotice {
            request_id,
            draft_key: draft_key.to_owned(),
            draft_version,
            source_slot: PREFLIGHT_SLOT_DIFF_ANNOTATIONS,
        };
        ui.preflight_revalidate.notify(ui, &notice);
        true
    }

    /// Handles background `blocking` failure or task cancellation (`P1-08`): clears `in_flight`
    /// and emits a terminal `Blocked` result + `PreflightRevalidateNotice` so `208` NEVER stalls
    /// permanently in `Loading`.
    #[allow(clippy::too_many_arguments)]
    pub fn fail_async_verification_for(
        &self,
        ui: &UiStore,
        request_id: u64,
        draft_key: &str,
        draft_version: u64,
        queue_item_id: Option<String>,
        started_git_epoch: u64,
        fingerprint: String,
        reason: String,
    ) -> bool {
        let track_key = PreflightTrackKey::for_request(draft_key, queue_item_id.clone());
        let _ = self.remove_matching_in_flight(&track_key, request_id);

        let version_is_latest = self
            .latest_version_by_draft
            .borrow()
            .get(&track_key)
            .is_some_and(|&(latest_ver, latest_req)| {
                latest_ver == draft_version && latest_req == request_id
            });
        if !version_is_latest {
            return false;
        }
        if !Self::request_still_matches_live_or_queue(
            ui,
            request_id,
            draft_key,
            draft_version,
            queue_item_id.as_deref(),
            &fingerprint,
        ) {
            return false;
        }

        let cur_epoch = self.git_epoch.get();
        if cur_epoch == started_git_epoch {
            let batch_result = DiffPreflightBatchResult {
                outcome: PreflightReviewOutcome::Blocked { reason },
                rebind_candidates: BTreeMap::new(),
                stale_annotation_ids: Vec::new(),
            };
            let cache_key = CachedPreflightKey {
                draft_key: draft_key.to_owned(),
                draft_version,
                fingerprint,
            };
            self.cached.borrow_mut().insert(
                cache_key,
                CachedPreflightEntry {
                    git_epoch: cur_epoch,
                    verified_at: Instant::now(),
                    is_queued: queue_item_id.is_some(),
                    result: batch_result,
                },
            );
        }
        self.notify_ui_updated();
        let notice = PreflightRevalidateNotice {
            request_id,
            draft_key: draft_key.to_owned(),
            draft_version,
            source_slot: PREFLIGHT_SLOT_DIFF_ANNOTATIONS,
        };
        ui.preflight_revalidate.notify(ui, &notice);
        true
    }

    /// Runs the configured verifier synchronously for a pending async request and feeds it through
    /// [`Self::complete_async_verification_for`].
    pub fn finish_pending_with_verifier(
        &self,
        ui: &UiStore,
        request: &PreflightReviewRequest,
    ) -> bool {
        let Ok(decoded) = Self::validate_structural_with_store(ui, request) else {
            return false;
        };
        let fingerprint = Self::annotations_fingerprint(&request.annotations);
        let queue_item_id =
            self.resolve_queue_item_id_for_completion(ui, request.request_id, &request.draft_key);
        let track_key = PreflightTrackKey::for_request(&request.draft_key, queue_item_id.clone());
        let started_epoch = self
            .in_flight
            .borrow()
            .get(&track_key)
            .map(|e| e.git_epoch)
            .unwrap_or_else(|| self.git_epoch.get());
        let result = Self::evaluate_anchors(self.verifier.as_ref(), request.request_id, &decoded);
        self.complete_async_verification_for(
            ui,
            request.request_id,
            &request.draft_key,
            request.draft_version,
            queue_item_id,
            started_epoch,
            fingerprint,
            result,
        )
    }

    /// Ages all cached entries for `draft_key` backward in time (test helper for TTL expiry).
    #[cfg(test)]
    pub(crate) fn expire_cached_ttl_for_test(&self, draft_key: &str) {
        for (k, entry) in self.cached.borrow_mut().iter_mut() {
            if k.draft_key == draft_key
                && let Some(past) = entry
                    .verified_at
                    .checked_sub(READY_CACHE_TTL + Duration::from_secs(1))
            {
                entry.verified_at = past;
            }
        }
    }

    /// Returns whether any live or queued track for `draft_key` currently has an in-flight async
    /// verification.
    pub fn has_in_flight(&self, draft_key: &str) -> bool {
        self.in_flight
            .borrow()
            .keys()
            .any(|k| k.draft_key == draft_key)
    }

    /// Returns whether the exact `(draft_key, queue_item_id)` track currently has an in-flight
    /// async verification (`P1-01`).
    pub fn has_in_flight_for(&self, draft_key: &str, queue_item_id: Option<&str>) -> bool {
        let key = PreflightTrackKey::for_request(draft_key, queue_item_id.map(str::to_owned));
        self.in_flight.borrow().contains_key(&key)
    }

    /// Reclaims in-flight tracking, per-track watermarks, and expired cache entries whenever
    /// `UiStore::preflight_cancelled` broadcasts a cancelled or evicted `request_id` (`N01`).
    pub fn on_preflight_cancelled(&self, ui: &UiStore, request_id: u64) -> bool {
        let mut changed = false;
        {
            let mut in_flight = self.in_flight.borrow_mut();
            let before = in_flight.len();
            in_flight.retain(|_, entry| entry.request_id != request_id);
            if in_flight.len() != before {
                changed = true;
            }
        }
        {
            let mut latest = self.latest_version_by_draft.borrow_mut();
            let before = latest.len();
            latest.retain(|_, &mut (_, latest_req)| latest_req != request_id);
            if latest.len() != before {
                changed = true;
            }
        }
        if self.prune_bounded_state(ui) {
            changed = true;
        }
        changed
    }

    /// Enforces bounded capacity on `latest_version_by_draft` and `cached`, pruning expired/stale
    /// entries first and preferentially evicting inactive queue-item watermarks whose
    /// `preflight_context` no longer exists in `UiStore` (`N01`).
    fn prune_bounded_state(&self, ui: &UiStore) -> bool {
        let cur_epoch = self.git_epoch.get();
        let mut changed = false;

        // 1. Prune expired / old-epoch cache entries, then enforce bounded cache capacity.
        {
            let mut cached = self.cached.borrow_mut();
            let before = cached.len();
            cached.retain(|_, entry| {
                entry.git_epoch == cur_epoch && entry.verified_at.elapsed() <= READY_CACHE_TTL
            });
            if cached.len() > MAX_PREFLIGHT_CACHE_ENTRIES {
                let overflow = cached.len().saturating_sub(MAX_PREFLIGHT_CACHE_ENTRIES);
                let mut by_age: Vec<(CachedPreflightKey, Instant)> = cached
                    .iter()
                    .map(|(k, v)| (k.clone(), v.verified_at))
                    .collect();
                by_age.sort_by_key(|(_, ts)| *ts);
                for (k, _) in by_age.into_iter().take(overflow) {
                    cached.remove(&k);
                }
            }
            if cached.len() != before {
                changed = true;
            }
        }

        // 2. Enforce bounded watermark capacity without holding any borrow across `ui` queries.
        let watermark_snapshot: Option<Vec<(PreflightTrackKey, u64)>> = {
            let latest = self.latest_version_by_draft.borrow();
            if latest.len() > MAX_PREFLIGHT_WATERMARKS {
                Some(
                    latest
                        .iter()
                        .map(|(k, &(_, req_id))| (k.clone(), req_id))
                        .collect(),
                )
            } else {
                None
            }
        };
        if let Some(entries) = watermark_snapshot {
            let overflow = entries.len().saturating_sub(MAX_PREFLIGHT_WATERMARKS);
            let mut ranked: Vec<(bool, u64, PreflightTrackKey)> = entries
                .into_iter()
                .map(|(k, req_id)| {
                    let still_active = ui.preflight_context(req_id).is_some();
                    (still_active, req_id, k)
                })
                .collect();
            // Evict inactive (no `preflight_context`) and oldest `request_id` entries first.
            ranked.sort_by_key(|(active, req_id, _)| (*active, *req_id));
            let mut latest = self.latest_version_by_draft.borrow_mut();
            for (_, req_id, key) in ranked.into_iter().take(overflow) {
                if latest.get(&key).is_some_and(|&(_, cur)| cur == req_id) {
                    latest.remove(&key);
                    changed = true;
                }
            }
        }

        changed
    }

    /// Returns whether a `(draft_key, queue_item_id)` track currently holds a watermark (`N01`).
    #[cfg(test)]
    pub(crate) fn has_watermark_for(&self, draft_key: &str, queue_item_id: Option<&str>) -> bool {
        let key = PreflightTrackKey::for_request(draft_key, queue_item_id.map(str::to_owned));
        self.latest_version_by_draft.borrow().contains_key(&key)
    }

    /// Returns current watermark count (`N01`).
    #[cfg(test)]
    pub(crate) fn watermark_count(&self) -> usize {
        self.latest_version_by_draft.borrow().len()
    }

    /// Returns current verified cache entry count (`N01`).
    #[cfg(test)]
    pub(crate) fn cached_count(&self) -> usize {
        self.cached.borrow().len()
    }

    /// Updates execution mode (`Async` vs `Sync`).
    pub fn set_mode(&self, mode: DiffPreflightExecutionMode) {
        *self.mode.borrow_mut() = mode;
    }
}

/// RAII cleanup guard ensuring canceled/dropped Diff preflight futures ALWAYS release `in_flight`
/// and notify waiting callers (`P1-08`).
pub(crate) struct DiffPreflightInFlightGuard {
    coord: Rc<DiffPreflightCoordinator>,
    track_key: PreflightTrackKey,
    request_id: u64,
    draft_version: u64,
    started_git_epoch: u64,
    fingerprint: String,
    ui_weak: std::rc::Weak<UiStore>,
    armed: bool,
}

impl DiffPreflightInFlightGuard {
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn new(
        coord: Rc<DiffPreflightCoordinator>,
        track_key: PreflightTrackKey,
        request_id: u64,
        draft_version: u64,
        started_git_epoch: u64,
        fingerprint: String,
        ui_weak: std::rc::Weak<UiStore>,
    ) -> Self {
        Self {
            coord,
            track_key,
            request_id,
            draft_version,
            started_git_epoch,
            fingerprint,
            ui_weak,
            armed: true,
        }
    }

    pub(crate) fn disarm(&mut self) {
        self.armed = false;
    }
}

impl Drop for DiffPreflightInFlightGuard {
    fn drop(&mut self) {
        if !self.armed {
            return;
        }
        let _ = self
            .coord
            .remove_matching_in_flight(&self.track_key, self.request_id);
        if let Some(ui_rc) = self.ui_weak.upgrade()
            && !*ui_rc.shutdown_closing.borrow()
        {
            let _ = self.coord.fail_async_verification_for(
                &ui_rc,
                self.request_id,
                &self.track_key.draft_key,
                self.draft_version,
                self.track_key.queue_item_id.clone(),
                self.started_git_epoch,
                self.fingerprint.clone(),
                "后台 Diff 预检任务已取消，请重试发送".to_owned(),
            );
        } else {
            self.coord.notify_ui_updated();
        }
    }
}

/// [`PreflightReviewPort`] adapter backed by [`DiffPreflightCoordinator`].
pub struct DiffPreflightReviewer {
    coordinator: Rc<DiffPreflightCoordinator>,
    ui_weak: RefCell<Option<std::rc::Weak<UiStore>>>,
}

impl DiffPreflightReviewer {
    pub fn new(coordinator: Rc<DiffPreflightCoordinator>, ui: Option<&Rc<UiStore>>) -> Self {
        Self {
            coordinator,
            ui_weak: RefCell::new(ui.map(Rc::downgrade)),
        }
    }

    pub fn coordinator(&self) -> Rc<DiffPreflightCoordinator> {
        Rc::clone(&self.coordinator)
    }
}

impl PreflightReviewPort for DiffPreflightReviewer {
    fn review_before_submit(
        &self,
        ui: &UiStore,
        request: &PreflightReviewRequest,
    ) -> PreflightReviewOutcome {
        let decoded = match DiffPreflightCoordinator::validate_structural_with_store(ui, request) {
            Ok(list) => list,
            Err(outcome) => return outcome,
        };
        if decoded.is_empty() {
            return PreflightReviewOutcome::Ready;
        }

        let fingerprint = DiffPreflightCoordinator::annotations_fingerprint(&request.annotations);
        let draft_key = request.draft_key.clone();
        let queue_item_id = ui
            .preflight_context(request.request_id)
            .and_then(|ctx| ctx.queue_item_id);
        let track_key = PreflightTrackKey::for_request(draft_key.clone(), queue_item_id.clone());
        let cache_key = CachedPreflightKey {
            draft_key: draft_key.clone(),
            draft_version: request.draft_version,
            fingerprint: fingerprint.clone(),
        };
        let cur_epoch = self.coordinator.git_epoch.get();

        // Check cached verified result strictly matching `(draft_key, draft_version, git_epoch,
        // fingerprint)` AND short `READY_CACHE_TTL` so workspace disk edits can NEVER permanently
        // bypass checks while queued/direct second-pass checks hit reliably (`P1-01`).
        if let Some(entry) = self.coordinator.cached.borrow().get(&cache_key).cloned() {
            let fresh_ttl = entry.verified_at.elapsed() <= READY_CACHE_TTL;
            if entry.git_epoch == cur_epoch && fresh_ttl {
                return match entry.result.outcome {
                    PreflightReviewOutcome::StaleLocked {
                        stale_annotation_ids,
                        reason,
                        ..
                    } => PreflightReviewOutcome::StaleLocked {
                        request_id: request.request_id,
                        stale_annotation_ids,
                        reason,
                    },
                    other => other,
                };
            }
        }

        // Advance monotonic `(draft_version, request_id)` watermark per `(draft_key, queue_item_id)`
        // track so live drafts and queued items never clobber each other (`P1-01`).
        {
            let mut latest = self.coordinator.latest_version_by_draft.borrow_mut();
            let entry = latest
                .entry(track_key.clone())
                .or_insert((request.draft_version, request.request_id));
            if request.draft_version > entry.0
                || (request.draft_version == entry.0 && request.request_id >= entry.1)
            {
                *entry = (request.draft_version, request.request_id);
            }
        }
        let _ = self.coordinator.prune_bounded_state(ui);

        // Sync mode executes verifier immediately.
        if *self.coordinator.mode.borrow() == DiffPreflightExecutionMode::Sync {
            let batch_res = DiffPreflightCoordinator::evaluate_anchors(
                self.coordinator.verifier.as_ref(),
                request.request_id,
                &decoded,
            );
            self.coordinator
                .apply_batch_observations(&draft_key, &batch_res);
            let outcome = batch_res.outcome.clone();
            self.coordinator.cached.borrow_mut().insert(
                cache_key,
                CachedPreflightEntry {
                    git_epoch: cur_epoch,
                    verified_at: Instant::now(),
                    is_queued: queue_item_id.is_some(),
                    result: batch_res,
                },
            );
            let _ = self.coordinator.prune_bounded_state(ui);
            self.coordinator.notify_ui_updated();
            return outcome;
        }

        self.coordinator.in_flight.borrow_mut().insert(
            track_key.clone(),
            InFlightPreflightEntry {
                request_id: request.request_id,
                git_epoch: cur_epoch,
                queue_item_id: queue_item_id.clone(),
            },
        );

        // P1-08: When inside a live NSH OS engine, spawn background verification under the stable
        // long-lived Owner (NEVER the caller's ephemeral dynamic Owner) with a Drop guard so
        // cancellation or blocking errors always clear `in_flight` and notify `208`.
        if nsh_core::element::try_os().is_some()
            && let Some(ui_weak) = self.ui_weak.borrow().clone()
            && let Some(ui_rc_owner) = ui_weak.upgrade()
        {
            let expected_thread = request
                .thread_id
                .as_deref()
                .filter(|s| !s.trim().is_empty())
                .or_else(|| {
                    (!request.draft_key.trim().is_empty()).then_some(request.draft_key.as_str())
                });
            let authoritative_root_bg =
                expected_thread.and_then(|tid| resolve_authoritative_worktree_root(ui, tid));
            let stable_owner = self
                .coordinator
                .task_owner
                .borrow()
                .unwrap_or(ui_rc_owner.app_owner);
            let verifier = std::sync::Arc::clone(&self.coordinator.verifier);
            let coord = Rc::clone(&self.coordinator);
            let req_id = request.request_id;
            let draft_ver = request.draft_version;
            let fp = fingerprint;
            let dk = draft_key;
            let qid = queue_item_id;
            let guard_track = track_key;
            stable_owner.run(move || {
                let _task = spawn(async move {
                    let mut guard = DiffPreflightInFlightGuard::new(
                        Rc::clone(&coord),
                        guard_track,
                        req_id,
                        draft_ver,
                        cur_epoch,
                        fp.clone(),
                        ui_weak.clone(),
                    );
                    let batch_res = blocking(move || {
                        // P2-2: disk-level `canonicalize` symlink/boundary recheck runs strictly
                        // inside background `blocking`, never on the UI thread!
                        if let Some(ref auth_root) = authoritative_root_bg {
                            for (ann_id, anchor) in &decoded {
                                if !verify_anchor_root_disk_canonical_blocking(
                                    &anchor.root,
                                    auth_root,
                                ) {
                                    return DiffPreflightBatchResult {
                                        outcome: PreflightReviewOutcome::Blocked {
                                            reason: format!(
                                                "Diff 批注（{ann_id}）记录的工作区根（{}）经磁盘规范化核验越出当前可信工作区根，请重新绑定或移除后再发送",
                                                anchor.root
                                            ),
                                        },
                                        rebind_candidates: BTreeMap::new(),
                                        stale_annotation_ids: Vec::new(),
                                    };
                                }
                            }
                        }
                        DiffPreflightCoordinator::evaluate_anchors(
                            verifier.as_ref(),
                            req_id,
                            &decoded,
                        )
                    })
                    .await;
                    guard.disarm();
                    if let Some(ui_rc) = ui_weak.upgrade() {
                        match batch_res {
                            Ok(batch_res) => {
                                let _ = coord.complete_async_verification_for(
                                    &ui_rc, req_id, &dk, draft_ver, qid, cur_epoch, fp, batch_res,
                                );
                            }
                            Err(_) => {
                                let _ = coord.fail_async_verification_for(
                                    &ui_rc,
                                    req_id,
                                    &dk,
                                    draft_ver,
                                    qid,
                                    cur_epoch,
                                    fp,
                                    "后台 Diff 预检执行异常中断，请重试发送".to_owned(),
                                );
                            }
                        }
                    } else {
                        let _ = coord.remove_matching_in_flight(
                            &PreflightTrackKey::for_request(&dk, qid),
                            req_id,
                        );
                    }
                });
            });
        }

        PreflightReviewOutcome::Loading {
            request_id: request.request_id,
        }
    }
}
