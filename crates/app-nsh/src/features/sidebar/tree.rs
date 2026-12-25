//! AC-1 four-level delegation tree, workspace pagination, pinned section, search bar,
//! and `DraggedThreadRef` sources (`WO-206`).
//!
//! 1:1 parity with `crates/app/src/sidebar/mod.rs`:
//! - Four-level delegation hierarchy (`depth 0` root -> `depth 1` child -> `depth 2` grandchild ->
//!   `depth 3` great-grandchild, capped indent + `L{depth}` badge for `depth >= 4`);
//! - Workspace root lazy-load pagination (`WORKSPACE_DEFAULT_VISIBLE_ROOTS = 5` + expand/collapse
//!   while protecting active/running/pending roots);
//! - Child list smart folding (`SIDEBAR_RECENT_CHILDREN_LIMIT = 5` + expand/collapse while protecting
//!   active/running/pending/unread branches);
//! - Descendant progress buckets (`Pending > Running > Failed > Completed > Idle`) + unread counts;
//! - Sidebar search strictly routed through `UiIntent::SearchThreads { consumer: SearchConsumer::Sidebar, .. }`
//!   with positive `page_size` (never pollutes `SearchConsumer::Palette`);
//! - Strictly `>= px(15.)` UI typography across all rows, badges, and buttons.

use std::collections::{BTreeMap, BTreeSet};
use std::rc::Rc;

use nsh_core::element::input;
use nsh_core::prelude::*;
use workbench_core::delegation::DelegationPhase;
use workbench_core::model::{
    DEFAULT_THREAD_SEARCH_PAGE_SIZE, HarnessKind, PeerConnectionStatus, PeerTransportKind,
    SidebarFilter, ThreadReference, ThreadRunState, ThreadSummary, WorkbenchStore,
    WorkspaceProject, is_uncategorized_workspace_id,
};
use workbench_core::peer::RemoteThreadSummary;
use workbench_core::theme::{SignalPriority, ThemeMode};

use crate::contracts::{
    FeatureCtx, OverlayDismissTarget, SearchConsumer, UiIntent, thread_drag_value,
};
use crate::theme::{
    NshTheme, TurnOutcome, local_thread_pref_key, remote_thread_pref_key, with_neutral_focus,
};

use super::needs_you::render_reactive_doing_glint;

use super::peer_panel::{
    SidebarHostFilter, filter_remote_threads, format_short_host_tag, remote_select_thread_intent,
    resolve_sidebar_host_filter,
};
use super::state::{SidebarState, ThreadContextMenuState, WorkspaceContextMenuState};

/// Maximum tree depth rendered with dedicated indent lanes (`1=child`, `2=grandchild`,
/// `3=great-grandchild`). Deeper nodes (`depth >= 4`) cap indent and show an `L{depth}` badge.
pub const TREE_MAX_FULL_DEPTH: usize = 3;
pub const DESCENDANT_INDENT_STEP_PX: f32 = 16.0;
pub const WORKSPACE_DEFAULT_VISIBLE_ROOTS: usize = 5;
pub const SIDEBAR_RECENT_CHILDREN_LIMIT: usize = 5;
pub const REMOTE_COLLAPSE_KEY_PREFIX: &str = "remote:";

/// Deterministic collapse-state key for a remote parent thread.
pub fn remote_parent_collapse_key(host_id: &str, thread_id: &str) -> String {
    format!("{REMOTE_COLLAPSE_KEY_PREFIX}{host_id}:{thread_id}")
}

/// Deterministic collapse key for a remote shared workspace group.
pub fn remote_workspace_collapse_key(host_id: &str, shared_workspace_id: &str) -> String {
    format!("remote_ws:{host_id}:{shared_workspace_id}")
}

/// Strips residual Markdown bold delimiters (`**`) from a sidebar session title.
pub fn strip_sidebar_markdown_bold(title: &str) -> String {
    title.replace("**", "")
}

/// Refined Harness visual identity matching v7.2 palette.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SidebarHarnessIcon {
    Codex,
    AgyGemini,
    Claude,
    Pi,
}

impl SidebarHarnessIcon {
    pub fn from_harness_and_model(harness: HarnessKind, model_id: Option<&str>) -> Self {
        match harness {
            HarnessKind::Codex => Self::Codex,
            HarnessKind::Agy => Self::AgyGemini,
            HarnessKind::Pi => {
                if model_id.is_some_and(|m| m.to_ascii_lowercase().contains("claude")) {
                    Self::Claude
                } else {
                    Self::Pi
                }
            }
        }
    }

    pub const fn glyph(self) -> &'static str {
        match self {
            Self::Codex => "◎",
            Self::AgyGemini => "✦",
            Self::Claude => "✳",
            Self::Pi => "π",
        }
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::Codex => "Codex",
            Self::AgyGemini => "agy",
            Self::Claude => "Claude",
            Self::Pi => "Pi",
        }
    }

    pub fn color(self, mode: ThemeMode) -> Hsla {
        let hex = match (self, mode) {
            (Self::Codex, ThemeMode::Dark) => 0x90b5ff,
            (Self::Codex, ThemeMode::Light) => 0x33598d,
            (Self::AgyGemini, ThemeMode::Dark) => 0xaaa7f4,
            (Self::AgyGemini, ThemeMode::Light) => 0x564993,
            (Self::Claude, ThemeMode::Dark) => 0xe2a473,
            (Self::Claude, ThemeMode::Light) => 0x89451c,
            (Self::Pi, ThemeMode::Dark) => 0x77cbb9,
            (Self::Pi, ThemeMode::Light) => 0x186153,
        };
        Hsla::from(rgb(hex))
    }
}

/// Restrained remote-host & unread accent tint matching v7.2 `--blue`.
pub fn v7_blue_tint(mode: ThemeMode) -> Hsla {
    let hex = match mode {
        ThemeMode::Dark => 0x91bce7,
        ThemeMode::Light => 0x2f5080,
    };
    Hsla::from(rgb(hex))
}

/// Inline urgency tier rendered directly on sidebar session rows (`WO-018`, `WO-029`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum ActiveSessionBadge {
    PendingApproval = 0,
    Running = 1,
    UnreadFailed = 2,
    UnreadDone = 3,
}

/// Mutually-exclusive progress bucket used to aggregate descendant status counts (`WO-020`, `WO-026`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DescendantProgressBucket {
    Pending,
    Running,
    Failed,
    Completed,
    Idle,
}

fn delegation_blocks_running(phase: DelegationPhase) -> bool {
    phase.is_terminal() || phase == DelegationPhase::UnknownDispatch
}

fn local_sidebar_state(thread: &ThreadSummary) -> &ThreadRunState {
    if thread.state.is_running()
        && thread
            .delegation_phase
            .is_some_and(delegation_blocks_running)
    {
        return &ThreadRunState::Idle;
    }
    &thread.state
}

pub fn local_thread_is_running(thread: &ThreadSummary, store: &WorkbenchStore) -> bool {
    match thread.delegation_phase {
        Some(phase) => {
            matches!(
                phase,
                DelegationPhase::Registered
                    | DelegationPhase::Dispatching
                    | DelegationPhase::Accepted
            )
        }
        None => {
            thread.state.is_running()
                || store
                    .agy_background_statuses
                    .get(&thread.id)
                    .is_some_and(|st| st.is_listening())
        }
    }
}

/// Classifies one local descendant thread into a mutually-exclusive progress bucket.
/// Priority: `Pending > Running > Failed > Completed > Idle`.
pub fn classify_descendant_progress(thread: &ThreadSummary) -> DescendantProgressBucket {
    if thread.has_pending_interactions() || thread.state == ThreadRunState::NeedsAttention {
        DescendantProgressBucket::Pending
    } else if local_sidebar_state(thread).is_running()
        || matches!(
            thread.delegation_phase,
            Some(
                DelegationPhase::Registered
                    | DelegationPhase::Dispatching
                    | DelegationPhase::Accepted
            )
        )
    {
        DescendantProgressBucket::Running
    } else if thread.delegation_phase == Some(DelegationPhase::Failed) {
        DescendantProgressBucket::Failed
    } else if thread.state == ThreadRunState::Completed
        || thread.delegation_phase == Some(DelegationPhase::Succeeded)
    {
        DescendantProgressBucket::Completed
    } else {
        DescendantProgressBucket::Idle
    }
}

/// Classifies one remote descendant thread into a mutually-exclusive progress bucket.
pub fn classify_remote_descendant_progress(
    remote: &RemoteThreadSummary,
) -> DescendantProgressBucket {
    if remote.pending_interaction_count > 0 || remote.state == ThreadRunState::NeedsAttention {
        DescendantProgressBucket::Pending
    } else if remote.state.is_running()
        || matches!(
            remote.delegation_phase,
            Some(
                DelegationPhase::Registered
                    | DelegationPhase::Dispatching
                    | DelegationPhase::Accepted
            )
        )
    {
        DescendantProgressBucket::Running
    } else if remote.delegation_phase == Some(DelegationPhase::Failed) {
        DescendantProgressBucket::Failed
    } else if remote.state == ThreadRunState::Completed
        || remote.delegation_phase == Some(DelegationPhase::Succeeded)
    {
        DescendantProgressBucket::Completed
    } else {
        DescendantProgressBucket::Idle
    }
}

/// Classifies direct activity of one local thread.
pub fn classify_local_thread_activity(
    thread: &ThreadSummary,
    store: &WorkbenchStore,
    unread_threads: &BTreeMap<String, TurnOutcome>,
) -> Option<ActiveSessionBadge> {
    if thread.has_pending_interactions() || thread.state == ThreadRunState::NeedsAttention {
        return Some(ActiveSessionBadge::PendingApproval);
    }
    if local_thread_is_running(thread, store) {
        return Some(ActiveSessionBadge::Running);
    }
    match unread_threads
        .get(&local_thread_pref_key(&thread.id))
        .copied()
    {
        Some(TurnOutcome::Failed) => Some(ActiveSessionBadge::UnreadFailed),
        Some(TurnOutcome::Done) => Some(ActiveSessionBadge::UnreadDone),
        None => None,
    }
}

/// Classifies direct activity of one remote thread.
pub fn classify_remote_thread_activity(
    remote: &RemoteThreadSummary,
    unread_threads: &BTreeMap<String, TurnOutcome>,
) -> Option<ActiveSessionBadge> {
    if remote.pending_interaction_count > 0 || remote.state == ThreadRunState::NeedsAttention {
        return Some(ActiveSessionBadge::PendingApproval);
    }
    let active_delegation = matches!(
        remote.delegation_phase,
        Some(
            DelegationPhase::Registered | DelegationPhase::Dispatching | DelegationPhase::Accepted
        )
    );
    if remote.state.is_running() || active_delegation {
        return Some(ActiveSessionBadge::Running);
    }
    match unread_threads
        .get(&remote_thread_pref_key(&remote.host_id, &remote.thread_id))
        .copied()
    {
        Some(TurnOutcome::Failed) => Some(ActiveSessionBadge::UnreadFailed),
        Some(TurnOutcome::Done) => Some(ActiveSessionBadge::UnreadDone),
        None => None,
    }
}

pub fn is_local_thread_active_for_filter(thread: &ThreadSummary, store: &WorkbenchStore) -> bool {
    matches!(
        classify_local_thread_activity(thread, store, &BTreeMap::new()),
        Some(ActiveSessionBadge::PendingApproval | ActiveSessionBadge::Running)
    )
}

pub fn is_remote_thread_active_for_filter(remote: &RemoteThreadSummary) -> bool {
    matches!(
        classify_remote_thread_activity(remote, &BTreeMap::new()),
        Some(ActiveSessionBadge::PendingApproval | ActiveSessionBadge::Running)
    )
}

/// Mutually exclusive trailing status rendered on one sidebar row (`WO-029`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SidebarRowStatus {
    Pending { count: usize },
    Running,
    UnreadFailed,
    UnreadDone,
    ReadFailed,
    ReadDoneChild,
    Idle,
}

/// Resolves the highest-priority trailing status for one sidebar row (`WO-029`).
pub fn resolve_row_status(
    has_pending: bool,
    pending_count: usize,
    is_running: bool,
    unread: Option<TurnOutcome>,
    is_failed_settled: bool,
    is_done_settled: bool,
    is_child: bool,
) -> SidebarRowStatus {
    if has_pending {
        return SidebarRowStatus::Pending {
            count: pending_count.max(1),
        };
    }
    if is_running {
        return SidebarRowStatus::Running;
    }
    match unread {
        Some(TurnOutcome::Failed) => return SidebarRowStatus::UnreadFailed,
        Some(TurnOutcome::Done) => return SidebarRowStatus::UnreadDone,
        None => {}
    }
    if is_failed_settled {
        return SidebarRowStatus::ReadFailed;
    }
    if is_child && is_done_settled {
        return SidebarRowStatus::ReadDoneChild;
    }
    SidebarRowStatus::Idle
}

/// Returns `true` when the row title should render in `SEMIBOLD` attention weight.
pub const fn row_title_needs_attention(
    status: SidebarRowStatus,
    unread: Option<TurnOutcome>,
) -> bool {
    matches!(
        status,
        SidebarRowStatus::Pending { .. }
            | SidebarRowStatus::UnreadFailed
            | SidebarRowStatus::UnreadDone
    ) || unread.is_some()
}

/// One visible node in the flattened sidebar parent-child thread tree (`AC-1`, `WO-004`, `WO-020`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SidebarTreeNode<'a> {
    pub thread: &'a ThreadSummary,
    pub depth: usize,
    pub child_count: usize,
    pub descendant_count: usize,
    pub completed_descendant_count: usize,
    pub running_descendant_count: usize,
    pub pending_descendant_count: usize,
    pub failed_descendant_count: usize,
    pub unread_descendant_count: usize,
    pub failed_unread_descendant_count: usize,
    pub collapsed: bool,
    pub is_last_sibling: bool,
    pub ancestor_continuations: Vec<bool>,
}

/// One root session and its visible descendants.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SidebarThreadFamily<'a> {
    pub root: SidebarTreeNode<'a>,
    pub descendants: Vec<SidebarTreeNode<'a>>,
}

/// One visible node in a remote host's flattened delegation tree.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SidebarRemoteTreeNode<'a> {
    pub remote: &'a RemoteThreadSummary,
    pub depth: usize,
    pub child_count: usize,
    pub descendant_count: usize,
    pub completed_descendant_count: usize,
    pub running_descendant_count: usize,
    pub pending_descendant_count: usize,
    pub failed_descendant_count: usize,
    pub unread_descendant_count: usize,
    pub failed_unread_descendant_count: usize,
    pub collapsed: bool,
    pub is_last_sibling: bool,
    pub ancestor_continuations: Vec<bool>,
}

/// One root remote session and its visible descendants inside an expanded remote host group.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SidebarRemoteThreadFamily<'a> {
    pub root: SidebarRemoteTreeNode<'a>,
    pub descendants: Vec<SidebarRemoteTreeNode<'a>>,
    pub latest_activity_ms: i64,
}

/// Deterministic horizontal geometry for a rendered sidebar descendant row (`depth >= 1`).
#[derive(Debug, Clone, PartialEq)]
pub struct DescendantRowGeometry {
    pub extra_indent_px: f32,
    pub branch_rail_x: Option<f32>,
    pub continuation_rail_xs: Vec<f32>,
    pub depth_badge: Option<String>,
}

/// Computes deterministic horizontal alignment and vertical guide rails for a descendant row.
pub fn compute_descendant_row_geometry(
    depth: usize,
    ancestor_continuations: &[bool],
) -> DescendantRowGeometry {
    let extra_levels = depth.saturating_sub(1).min(TREE_MAX_FULL_DEPTH);
    let extra_indent_px = (extra_levels as f32) * DESCENDANT_INDENT_STEP_PX;
    let branch_rail_x = (depth > 1).then_some(extra_indent_px);

    let mut continuation_rail_xs = Vec::new();
    if depth > 1 {
        let max_ancestor_depth = (depth - 1).min(TREE_MAX_FULL_DEPTH);
        for ancestor_depth in 2..=max_ancestor_depth {
            let idx = ancestor_depth - 1;
            if ancestor_continuations.get(idx).copied().unwrap_or(false) {
                continuation_rail_xs
                    .push(((ancestor_depth - 1) as f32) * DESCENDANT_INDENT_STEP_PX);
            }
        }
    }

    let depth_badge = (depth > TREE_MAX_FULL_DEPTH).then(|| format!("L{depth}"));
    DescendantRowGeometry {
        extra_indent_px,
        branch_rail_x,
        continuation_rail_xs,
        depth_badge,
    }
}

/// Builds a deterministic parent-child hierarchy honoring `detached_threads` and computing
/// descendant progress buckets & unread counts (`AC-1`, `WO-004`, `WO-018`, `WO-029`).
pub fn build_sidebar_thread_tree_with_unread<'a>(
    threads: &[&'a ThreadSummary],
    collapsed_parents: &BTreeSet<String>,
    detached_threads: &BTreeSet<String>,
    unread_threads: &BTreeMap<String, TurnOutcome>,
) -> Vec<SidebarTreeNode<'a>> {
    let present_ids: BTreeSet<&str> = threads.iter().map(|t| t.id.as_str()).collect();
    let mut children_by_parent: BTreeMap<&str, Vec<&'a ThreadSummary>> = BTreeMap::new();
    let mut roots: Vec<&'a ThreadSummary> = Vec::new();

    for &thread in threads {
        let is_detached = detached_threads.contains(&local_thread_pref_key(&thread.id));
        let parent_in_group = (!is_detached)
            .then(|| {
                thread
                    .parent_thread_id
                    .as_deref()
                    .map(str::trim)
                    .filter(|pid| {
                        !pid.is_empty() && *pid != thread.id.as_str() && present_ids.contains(pid)
                    })
            })
            .flatten();
        if let Some(pid) = parent_in_group {
            children_by_parent.entry(pid).or_default().push(thread);
        } else {
            roots.push(thread);
        }
    }
    for children in children_by_parent.values_mut() {
        children.sort_by(|a, b| {
            b.updated_at_ms
                .cmp(&a.updated_at_ms)
                .then_with(|| a.id.cmp(&b.id))
        });
    }

    let mut out = Vec::with_capacity(threads.len());
    let mut visited: BTreeSet<&str> = BTreeSet::new();

    fn collect_stats<'a>(
        parent_id: &str,
        children_by_parent: &BTreeMap<&str, Vec<&'a ThreadSummary>>,
        already_visited: &BTreeSet<&'a str>,
        unread_threads: &BTreeMap<String, TurnOutcome>,
        counted: &mut BTreeSet<&'a str>,
    ) -> (usize, usize, usize, usize, usize, usize, usize) {
        let mut total = 0usize;
        let mut completed = 0usize;
        let mut running = 0usize;
        let mut pending = 0usize;
        let mut failed = 0usize;
        let mut unread = 0usize;
        let mut failed_unread = 0usize;
        if let Some(children) = children_by_parent.get(parent_id) {
            for child in children {
                let cid = child.id.as_str();
                if already_visited.contains(cid) || !counted.insert(cid) {
                    continue;
                }
                total += 1;
                match classify_descendant_progress(child) {
                    DescendantProgressBucket::Pending => pending += 1,
                    DescendantProgressBucket::Running => running += 1,
                    DescendantProgressBucket::Failed => failed += 1,
                    DescendantProgressBucket::Completed => completed += 1,
                    DescendantProgressBucket::Idle => {}
                }
                if let Some(outcome) = unread_threads.get(&local_thread_pref_key(cid)).copied() {
                    unread += 1;
                    if outcome == TurnOutcome::Failed {
                        failed_unread += 1;
                    }
                }
                let (st, sc, sr, sp, sf, su, sfu) = collect_stats(
                    cid,
                    children_by_parent,
                    already_visited,
                    unread_threads,
                    counted,
                );
                total += st;
                completed += sc;
                running += sr;
                pending += sp;
                failed += sf;
                unread += su;
                failed_unread += sfu;
            }
        }
        (
            total,
            completed,
            running,
            pending,
            failed,
            unread,
            failed_unread,
        )
    }

    fn mark_visited<'a>(
        parent_id: &str,
        children_by_parent: &BTreeMap<&str, Vec<&'a ThreadSummary>>,
        visited: &mut BTreeSet<&'a str>,
    ) {
        if let Some(children) = children_by_parent.get(parent_id) {
            for child in children {
                if visited.insert(child.id.as_str()) {
                    mark_visited(child.id.as_str(), children_by_parent, visited);
                }
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn push_subtree<'a>(
        thread: &'a ThreadSummary,
        depth: usize,
        is_last_sibling: bool,
        ancestor_continuations: &mut Vec<bool>,
        children_by_parent: &BTreeMap<&str, Vec<&'a ThreadSummary>>,
        collapsed_parents: &BTreeSet<String>,
        unread_threads: &BTreeMap<String, TurnOutcome>,
        visited: &mut BTreeSet<&'a str>,
        out: &mut Vec<SidebarTreeNode<'a>>,
    ) {
        if !visited.insert(thread.id.as_str()) {
            return;
        }
        let effective_children: Vec<&'a ThreadSummary> = children_by_parent
            .get(thread.id.as_str())
            .map(|kids| {
                kids.iter()
                    .copied()
                    .filter(|c| !visited.contains(c.id.as_str()))
                    .collect()
            })
            .unwrap_or_default();

        let mut counted = BTreeSet::new();
        let (
            descendant_count,
            completed_descendant_count,
            running_descendant_count,
            pending_descendant_count,
            failed_descendant_count,
            unread_descendant_count,
            failed_unread_descendant_count,
        ) = collect_stats(
            thread.id.as_str(),
            children_by_parent,
            visited,
            unread_threads,
            &mut counted,
        );
        let child_count = effective_children.len();
        let collapsed = child_count > 0 && collapsed_parents.contains(&thread.id);

        out.push(SidebarTreeNode {
            thread,
            depth,
            child_count,
            descendant_count,
            completed_descendant_count,
            running_descendant_count,
            pending_descendant_count,
            failed_descendant_count,
            unread_descendant_count,
            failed_unread_descendant_count,
            collapsed,
            is_last_sibling,
            ancestor_continuations: ancestor_continuations.clone(),
        });

        if collapsed {
            mark_visited(thread.id.as_str(), children_by_parent, visited);
            return;
        }

        if depth >= 1 {
            ancestor_continuations.push(!is_last_sibling);
        }
        let len = effective_children.len();
        for (idx, child) in effective_children.into_iter().enumerate() {
            push_subtree(
                child,
                depth + 1,
                idx + 1 == len,
                ancestor_continuations,
                children_by_parent,
                collapsed_parents,
                unread_threads,
                visited,
                out,
            );
        }
        if depth >= 1 {
            ancestor_continuations.pop();
        }
    }

    let mut ancestor_continuations = Vec::new();
    let root_len = roots.len();
    for (idx, root) in roots.into_iter().enumerate() {
        push_subtree(
            root,
            0,
            idx + 1 == root_len,
            &mut ancestor_continuations,
            &children_by_parent,
            collapsed_parents,
            unread_threads,
            &mut visited,
            &mut out,
        );
    }

    // Cycle fallback
    if visited.len() < threads.len() {
        for &thread in threads {
            if !visited.contains(thread.id.as_str()) {
                push_subtree(
                    thread,
                    0,
                    true,
                    &mut ancestor_continuations,
                    &children_by_parent,
                    collapsed_parents,
                    unread_threads,
                    &mut visited,
                    &mut out,
                );
            }
        }
    }

    out
}

/// Builds a deterministic remote parent-child hierarchy with progress buckets and unread counts.
pub fn build_sidebar_remote_thread_tree_with_unread<'a>(
    threads: &[&'a RemoteThreadSummary],
    host_id: &str,
    collapsed_parents: &BTreeSet<String>,
    detached_threads: &BTreeSet<String>,
    unread_threads: &BTreeMap<String, TurnOutcome>,
) -> Vec<SidebarRemoteTreeNode<'a>> {
    let present_ids: BTreeSet<&str> = threads.iter().map(|t| t.thread_id.as_str()).collect();
    let mut children_by_parent: BTreeMap<&str, Vec<&'a RemoteThreadSummary>> = BTreeMap::new();
    let mut roots: Vec<&'a RemoteThreadSummary> = Vec::new();

    for &thread in threads {
        let is_detached =
            detached_threads.contains(&remote_thread_pref_key(host_id, &thread.thread_id));
        let parent_in_group = (!is_detached)
            .then(|| {
                thread
                    .parent_thread_id
                    .as_deref()
                    .map(str::trim)
                    .filter(|pid| {
                        !pid.is_empty()
                            && *pid != thread.thread_id.as_str()
                            && present_ids.contains(pid)
                    })
            })
            .flatten();
        if let Some(pid) = parent_in_group {
            children_by_parent.entry(pid).or_default().push(thread);
        } else {
            roots.push(thread);
        }
    }
    for children in children_by_parent.values_mut() {
        children.sort_by(|a, b| {
            b.updated_at_ms
                .cmp(&a.updated_at_ms)
                .then_with(|| a.thread_id.cmp(&b.thread_id))
        });
    }

    let mut out = Vec::with_capacity(threads.len());
    let mut visited: BTreeSet<&str> = BTreeSet::new();

    fn collect_stats<'a>(
        parent_id: &str,
        host_id: &str,
        children_by_parent: &BTreeMap<&str, Vec<&'a RemoteThreadSummary>>,
        already_visited: &BTreeSet<&'a str>,
        unread_threads: &BTreeMap<String, TurnOutcome>,
        counted: &mut BTreeSet<&'a str>,
    ) -> (usize, usize, usize, usize, usize, usize, usize) {
        let mut total = 0usize;
        let mut completed = 0usize;
        let mut running = 0usize;
        let mut pending = 0usize;
        let mut failed = 0usize;
        let mut unread = 0usize;
        let mut failed_unread = 0usize;
        if let Some(children) = children_by_parent.get(parent_id) {
            for child in children {
                let cid = child.thread_id.as_str();
                if already_visited.contains(cid) || !counted.insert(cid) {
                    continue;
                }
                total += 1;
                match classify_remote_descendant_progress(child) {
                    DescendantProgressBucket::Pending => pending += 1,
                    DescendantProgressBucket::Running => running += 1,
                    DescendantProgressBucket::Failed => failed += 1,
                    DescendantProgressBucket::Completed => completed += 1,
                    DescendantProgressBucket::Idle => {}
                }
                if let Some(outcome) = unread_threads
                    .get(&remote_thread_pref_key(host_id, cid))
                    .copied()
                {
                    unread += 1;
                    if outcome == TurnOutcome::Failed {
                        failed_unread += 1;
                    }
                }
                let (st, sc, sr, sp, sf, su, sfu) = collect_stats(
                    cid,
                    host_id,
                    children_by_parent,
                    already_visited,
                    unread_threads,
                    counted,
                );
                total += st;
                completed += sc;
                running += sr;
                pending += sp;
                failed += sf;
                unread += su;
                failed_unread += sfu;
            }
        }
        (
            total,
            completed,
            running,
            pending,
            failed,
            unread,
            failed_unread,
        )
    }

    fn mark_visited<'a>(
        parent_id: &str,
        children_by_parent: &BTreeMap<&str, Vec<&'a RemoteThreadSummary>>,
        visited: &mut BTreeSet<&'a str>,
    ) {
        if let Some(children) = children_by_parent.get(parent_id) {
            for child in children {
                if visited.insert(child.thread_id.as_str()) {
                    mark_visited(child.thread_id.as_str(), children_by_parent, visited);
                }
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn push_subtree<'a>(
        thread: &'a RemoteThreadSummary,
        host_id: &str,
        depth: usize,
        is_last_sibling: bool,
        ancestor_continuations: &mut Vec<bool>,
        children_by_parent: &BTreeMap<&str, Vec<&'a RemoteThreadSummary>>,
        collapsed_parents: &BTreeSet<String>,
        unread_threads: &BTreeMap<String, TurnOutcome>,
        visited: &mut BTreeSet<&'a str>,
        out: &mut Vec<SidebarRemoteTreeNode<'a>>,
    ) {
        if !visited.insert(thread.thread_id.as_str()) {
            return;
        }
        let effective_children: Vec<&'a RemoteThreadSummary> = children_by_parent
            .get(thread.thread_id.as_str())
            .map(|kids| {
                kids.iter()
                    .copied()
                    .filter(|c| !visited.contains(c.thread_id.as_str()))
                    .collect()
            })
            .unwrap_or_default();

        let mut counted = BTreeSet::new();
        let (
            descendant_count,
            completed_descendant_count,
            running_descendant_count,
            pending_descendant_count,
            failed_descendant_count,
            unread_descendant_count,
            failed_unread_descendant_count,
        ) = collect_stats(
            thread.thread_id.as_str(),
            host_id,
            children_by_parent,
            visited,
            unread_threads,
            &mut counted,
        );
        let child_count = effective_children.len();
        let collapse_key = remote_parent_collapse_key(host_id, &thread.thread_id);
        let collapsed = child_count > 0 && collapsed_parents.contains(&collapse_key);

        out.push(SidebarRemoteTreeNode {
            remote: thread,
            depth,
            child_count,
            descendant_count,
            completed_descendant_count,
            running_descendant_count,
            pending_descendant_count,
            failed_descendant_count,
            unread_descendant_count,
            failed_unread_descendant_count,
            collapsed,
            is_last_sibling,
            ancestor_continuations: ancestor_continuations.clone(),
        });

        if collapsed {
            mark_visited(thread.thread_id.as_str(), children_by_parent, visited);
            return;
        }

        if depth >= 1 {
            ancestor_continuations.push(!is_last_sibling);
        }
        let len = effective_children.len();
        for (idx, child) in effective_children.into_iter().enumerate() {
            push_subtree(
                child,
                host_id,
                depth + 1,
                idx + 1 == len,
                ancestor_continuations,
                children_by_parent,
                collapsed_parents,
                unread_threads,
                visited,
                out,
            );
        }
        if depth >= 1 {
            ancestor_continuations.pop();
        }
    }

    let mut ancestor_continuations = Vec::new();
    let root_len = roots.len();
    for (idx, root) in roots.into_iter().enumerate() {
        push_subtree(
            root,
            host_id,
            0,
            idx + 1 == root_len,
            &mut ancestor_continuations,
            &children_by_parent,
            collapsed_parents,
            unread_threads,
            &mut visited,
            &mut out,
        );
    }

    if visited.len() < threads.len() {
        for &thread in threads {
            if !visited.contains(thread.thread_id.as_str()) {
                push_subtree(
                    thread,
                    host_id,
                    0,
                    true,
                    &mut ancestor_continuations,
                    &children_by_parent,
                    collapsed_parents,
                    unread_threads,
                    &mut visited,
                    &mut out,
                );
            }
        }
    }

    out
}

/// Partition flattened local tree nodes into root families without changing display order.
pub fn group_sidebar_thread_families<'a>(
    nodes: Vec<SidebarTreeNode<'a>>,
) -> Vec<SidebarThreadFamily<'a>> {
    let mut families: Vec<SidebarThreadFamily<'a>> = Vec::new();
    for node in nodes {
        if node.depth == 0 || families.is_empty() {
            families.push(SidebarThreadFamily {
                root: node,
                descendants: Vec::new(),
            });
        } else if let Some(current) = families.last_mut() {
            current.descendants.push(node);
        }
    }
    families
}

/// Partition flattened remote tree nodes into `(root, descendants)` families.
pub fn group_sidebar_remote_thread_families<'a>(
    nodes: Vec<SidebarRemoteTreeNode<'a>>,
) -> Vec<(SidebarRemoteTreeNode<'a>, Vec<SidebarRemoteTreeNode<'a>>)> {
    let mut families: Vec<(SidebarRemoteTreeNode<'a>, Vec<SidebarRemoteTreeNode<'a>>)> = Vec::new();
    for node in nodes {
        if node.depth == 0 || families.is_empty() {
            families.push((node, Vec::new()));
        } else if let Some(current) = families.last_mut() {
            current.1.push(node);
        }
    }
    families
}

/// Projection slice describing which root families in one local workspace are visible (`WO-112`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkspaceVisibleRootsSlice {
    pub visible_indices: Vec<usize>,
    pub workspace_total_roots: usize,
    pub hidden_count: usize,
    pub can_collapse: bool,
}

/// Computes unloaded SQLite root count for a workspace (`WO-112`).
pub fn compute_unloaded_workspace_roots(
    loaded_normal_roots: usize,
    pinned_root_count: usize,
    db_root_total: Option<usize>,
) -> usize {
    let Some(db_total) = db_root_total else {
        return 0;
    };
    let loaded_total = loaded_normal_roots.saturating_add(pinned_root_count);
    db_total.saturating_sub(loaded_total)
}

/// Selects visible root family indices for a local workspace under the per-workspace lazy
/// pagination policy (`WORKSPACE_DEFAULT_VISIBLE_ROOTS = 5`, protecting active/running/pending roots).
pub fn select_visible_workspace_roots(
    protected_roots: &[bool],
    unloaded_sqlite_roots: usize,
    expanded_all: bool,
    bypass_truncation: bool,
) -> WorkspaceVisibleRootsSlice {
    if bypass_truncation {
        return WorkspaceVisibleRootsSlice {
            visible_indices: (0..protected_roots.len()).collect(),
            workspace_total_roots: protected_roots.len(),
            hidden_count: 0,
            can_collapse: false,
        };
    }

    let workspace_total_roots = protected_roots.len().saturating_add(unloaded_sqlite_roots);
    if expanded_all {
        let visible_indices: Vec<usize> = (0..protected_roots.len()).collect();
        let hidden_count = workspace_total_roots.saturating_sub(visible_indices.len());
        return WorkspaceVisibleRootsSlice {
            visible_indices,
            workspace_total_roots,
            hidden_count,
            can_collapse: hidden_count == 0
                && workspace_total_roots > WORKSPACE_DEFAULT_VISIBLE_ROOTS,
        };
    }

    let mut visible_indices = Vec::with_capacity(
        protected_roots
            .len()
            .min(WORKSPACE_DEFAULT_VISIBLE_ROOTS + 2),
    );
    for (idx, &is_protected) in protected_roots.iter().enumerate() {
        if idx < WORKSPACE_DEFAULT_VISIBLE_ROOTS || is_protected {
            visible_indices.push(idx);
        }
    }
    let hidden_count = workspace_total_roots.saturating_sub(visible_indices.len());
    WorkspaceVisibleRootsSlice {
        visible_indices,
        workspace_total_roots,
        hidden_count,
        can_collapse: false,
    }
}

/// Projection result for smart-folding long L3 child session lists (`SIDEBAR_RECENT_CHILDREN_LIMIT = 5`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VisibleChildSlice {
    pub visible_indices: Vec<usize>,
    pub hidden_count: usize,
    pub can_collapse: bool,
}

/// Selects visible child indices under the smart-folding policy (`WO-056` / `WO-062`).
pub fn select_visible_children(nodes: &[(usize, bool)], expanded_all: bool) -> VisibleChildSlice {
    if nodes.is_empty() {
        return VisibleChildSlice {
            visible_indices: Vec::new(),
            hidden_count: 0,
            can_collapse: false,
        };
    }

    let mut branches: Vec<std::ops::Range<usize>> = Vec::new();
    let mut branch_start = 0usize;
    for (idx, &(depth, _)) in nodes.iter().enumerate().skip(1) {
        if depth <= 1 {
            branches.push(branch_start..idx);
            branch_start = idx;
        }
    }
    branches.push(branch_start..nodes.len());

    let mut folded_visible: Vec<usize> = Vec::with_capacity(nodes.len());
    let mut would_hide_count = 0usize;
    for (branch_idx, range) in branches.into_iter().enumerate() {
        let protected = range.clone().any(|idx| nodes[idx].1);
        if branch_idx < SIDEBAR_RECENT_CHILDREN_LIMIT || protected {
            folded_visible.extend(range);
        } else {
            would_hide_count += range.len();
        }
    }

    if expanded_all || would_hide_count == 0 {
        VisibleChildSlice {
            visible_indices: (0..nodes.len()).collect(),
            hidden_count: 0,
            can_collapse: expanded_all && would_hide_count > 0,
        }
    } else {
        VisibleChildSlice {
            visible_indices: folded_visible,
            hidden_count: would_hide_count,
            can_collapse: false,
        }
    }
}

/// One permanent workspace group in the left sidebar tree, preserving 0-thread empty projects.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SidebarWorkspaceGroup<'a> {
    pub workspace: &'a WorkspaceProject,
    pub threads: Vec<&'a ThreadSummary>,
}

fn retain_active_threads_with_ancestors<'a, T, IdFn, ParentFn, ActiveFn, SearchFn>(
    threads: &[&'a T],
    id_of: IdFn,
    parent_of: ParentFn,
    is_active: ActiveFn,
    matches_search: SearchFn,
) -> Vec<&'a T>
where
    IdFn: Fn(&'a T) -> &'a str,
    ParentFn: Fn(&'a T) -> Option<&'a str>,
    ActiveFn: Fn(&'a T) -> bool,
    SearchFn: Fn(&'a T) -> bool,
{
    if threads.is_empty() {
        return Vec::new();
    }
    let by_id: BTreeMap<&'a str, &'a T> = threads.iter().map(|&t| (id_of(t), t)).collect();
    let mut keep_ids: BTreeSet<&'a str> = BTreeSet::new();

    for &thread in threads {
        if !is_active(thread) {
            continue;
        }
        let mut chain: Vec<&'a str> = Vec::new();
        let mut visited: BTreeSet<&'a str> = BTreeSet::new();
        let mut chain_matches_search = false;
        let mut cursor = Some(thread);
        while let Some(node) = cursor {
            let nid = id_of(node);
            if !visited.insert(nid) {
                break;
            }
            if matches_search(node) {
                chain_matches_search = true;
            }
            chain.push(nid);
            cursor = parent_of(node)
                .map(str::trim)
                .filter(|pid| !pid.is_empty() && *pid != nid)
                .and_then(|pid| by_id.get(pid).copied());
        }
        if chain_matches_search {
            keep_ids.extend(chain);
        }
    }

    threads
        .iter()
        .copied()
        .filter(|&t| keep_ids.contains(id_of(t)))
        .collect()
}

/// Collects permanent workspace groups for the left sidebar tree, pinning「未分类」at top.
///
/// Uses `store.sqlite_search_result_ids` whenever populated (`P1-2`). Live UI renders call
/// [`sidebar_workspace_groups_with_sqlite_mode`] with `state.sqlite_search_matches(...)` so
/// in-flight typed queries fall back cleanly to in-memory matching until Core replies.
pub fn sidebar_workspace_groups<'a>(
    store: &'a WorkbenchStore,
    query_override: Option<&str>,
    inbox_only_override: Option<bool>,
) -> Vec<SidebarWorkspaceGroup<'a>> {
    sidebar_workspace_groups_with_sqlite_mode(
        store,
        query_override,
        inbox_only_override,
        store.sqlite_search_result_ids.is_some(),
    )
}

/// Collects permanent workspace groups with explicit control over whether
/// `store.sqlite_search_result_ids` matches the active search query (`P1-2`).
pub fn sidebar_workspace_groups_with_sqlite_mode<'a>(
    store: &'a WorkbenchStore,
    query_override: Option<&str>,
    inbox_only_override: Option<bool>,
    use_sqlite_search_results: bool,
) -> Vec<SidebarWorkspaceGroup<'a>> {
    let raw_query = query_override.unwrap_or(&store.filter.search_query);
    let query = raw_query.trim().to_lowercase();
    let has_query = !query.is_empty();
    let active_only = inbox_only_override.unwrap_or(store.filter.inbox_only);
    let matched_set: Option<BTreeSet<&str>> = if use_sqlite_search_results {
        store
            .sqlite_search_result_ids
            .as_ref()
            .map(|ids| ids.iter().map(String::as_str).collect())
    } else {
        None
    };
    let search_only_filter = SidebarFilter {
        search_query: raw_query.to_owned(),
        inbox_only: false,
    };

    let mut groups: Vec<SidebarWorkspaceGroup<'a>> = store
        .workspaces
        .iter()
        .filter_map(|workspace| {
            let threads: Vec<&ThreadSummary> = if active_only {
                let ws_threads: Vec<&ThreadSummary> = store
                    .threads
                    .iter()
                    .filter(|t| t.workspace_id == workspace.id)
                    .collect();
                let ws_matches_query = has_query
                    && (workspace.name.to_lowercase().contains(&query)
                        || workspace.path.to_lowercase().contains(&query));
                retain_active_threads_with_ancestors(
                    &ws_threads,
                    |t| t.id.as_str(),
                    |t| t.parent_thread_id.as_deref(),
                    |t| is_local_thread_active_for_filter(t, store),
                    |t| {
                        !has_query
                            || ws_matches_query
                            || matched_set
                                .as_ref()
                                .is_some_and(|set| set.contains(t.id.as_str()))
                            || search_only_filter.matches_thread(t)
                    },
                )
            } else {
                match (
                    store.sqlite_search_result_ids.as_ref(),
                    matched_set.as_ref(),
                ) {
                    (Some(matched_ids), Some(set)) if use_sqlite_search_results => matched_ids
                        .iter()
                        .filter_map(|id| store.threads.iter().find(|t| t.id == *id))
                        .filter(|t| t.workspace_id == workspace.id && set.contains(t.id.as_str()))
                        .collect(),
                    _ => store
                        .threads
                        .iter()
                        .filter(|t| {
                            t.workspace_id == workspace.id && search_only_filter.matches_thread(t)
                        })
                        .collect(),
                }
            };
            let workspace_matches = has_query
                && !active_only
                && (workspace.name.to_lowercase().contains(&query)
                    || workspace.path.to_lowercase().contains(&query));
            if (!has_query && !active_only) || !threads.is_empty() || workspace_matches {
                Some(SidebarWorkspaceGroup { workspace, threads })
            } else {
                None
            }
        })
        .collect();
    groups.sort_by_key(|g| !is_uncategorized_workspace_id(&g.workspace.id));
    groups
}

/// One local root family shown either inside「置顶」or under its local workspace.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SidebarLocalFamilyEntry<'a> {
    pub workspace_id: &'a str,
    pub workspace_name: &'a str,
    pub family: SidebarThreadFamily<'a>,
    pub activity: Option<ActiveSessionBadge>,
    pub latest_activity_ms: i64,
}

/// One remote root family shown either inside「置顶」or under its remote shared workspace.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SidebarRemoteWorkspaceFamilyEntry<'a> {
    pub host_id: &'a str,
    pub host_display_name: String,
    pub peer_status: PeerConnectionStatus,
    pub transport: PeerTransportKind,
    pub shared_workspace_id: &'a str,
    pub family: SidebarRemoteThreadFamily<'a>,
    pub activity: Option<ActiveSessionBadge>,
}

/// Lightweight remote pending entry synthesized from synced `pending_interactions`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SidebarRemotePendingEntry {
    pub host_id: String,
    pub host_display_name: String,
    pub peer_status: PeerConnectionStatus,
    pub transport: PeerTransportKind,
    pub shared_workspace_id: String,
    pub thread_id: String,
    pub thread_title: String,
    pub harness: HarnessKind,
    pub first_interaction_id: String,
    pub first_summary: String,
    pub pending_count: usize,
    pub updated_at_ms: i64,
}

/// Unified entry inside the top「置顶」section combining pinned local and remote sessions.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SidebarPinnedEntry<'a> {
    Local(SidebarLocalFamilyEntry<'a>),
    Remote(SidebarRemoteWorkspaceFamilyEntry<'a>),
    RemotePending(SidebarRemotePendingEntry),
}

impl SidebarPinnedEntry<'_> {
    pub fn sort_timestamp_ms(&self) -> i64 {
        match self {
            Self::Local(e) => e.latest_activity_ms,
            Self::Remote(e) => e.family.latest_activity_ms,
            Self::RemotePending(e) => e.updated_at_ms,
        }
    }

    fn sort_tiebreak_key(&self) -> (&str, &str) {
        match self {
            Self::Local(e) => ("", e.family.root.thread.id.as_str()),
            Self::Remote(e) => (e.host_id, e.family.root.remote.thread_id.as_str()),
            Self::RemotePending(e) => (e.host_id.as_str(), e.thread_id.as_str()),
        }
    }
}

/// One visible local workspace section, always retaining 0-thread empty workspaces.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SidebarLocalWorkspaceSection<'a> {
    pub workspace: &'a WorkspaceProject,
    pub families: Vec<SidebarLocalFamilyEntry<'a>>,
    pub total_thread_count: usize,
    pub pinned_thread_count: usize,
    pub pinned_root_count: usize,
    pub unread_thread_keys: Vec<String>,
}

/// One visible remote shared workspace section grouped by `(host_id, shared_workspace_id)`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SidebarRemoteWorkspaceSection<'a> {
    pub host_id: &'a str,
    pub host_display_name: String,
    pub peer_status: PeerConnectionStatus,
    pub transport: PeerTransportKind,
    pub shared_workspace_id: String,
    pub workspace_name: String,
    pub families: Vec<SidebarRemoteWorkspaceFamilyEntry<'a>>,
    pub pending_unloaded: Vec<SidebarRemotePendingEntry>,
    pub total_thread_count: usize,
    pub pinned_thread_count: usize,
    pub latest_activity_ms: i64,
    pub unread_thread_keys: Vec<String>,
}

/// Unified workspace section in the sidebar「工作区」area.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SidebarWorkspaceSection<'a> {
    Local(SidebarLocalWorkspaceSection<'a>),
    Remote(SidebarRemoteWorkspaceSection<'a>),
}

/// Complete redesigned left-sidebar projection (`WO-018`, `WO-206`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SidebarProjection<'a> {
    pub effective_filter: SidebarHostFilter,
    pub pinned_entries: Vec<SidebarPinnedEntry<'a>>,
    pub workspaces: Vec<SidebarWorkspaceSection<'a>>,
}

fn collect_local_subtree_activity(
    root: &ThreadSummary,
    children_by_parent: &BTreeMap<&str, Vec<&ThreadSummary>>,
    store: &WorkbenchStore,
    unread_threads: &BTreeMap<String, TurnOutcome>,
) -> (Option<ActiveSessionBadge>, i64) {
    let mut best = classify_local_thread_activity(root, store, unread_threads);
    let mut latest_ms = root.updated_at_ms;
    let mut stack = vec![root.id.as_str()];
    let mut seen = BTreeSet::new();
    seen.insert(root.id.as_str());

    while let Some(pid) = stack.pop() {
        if let Some(children) = children_by_parent.get(pid) {
            for &child in children {
                if !seen.insert(child.id.as_str()) {
                    continue;
                }
                latest_ms = latest_ms.max(child.updated_at_ms);
                if let Some(badge) = classify_local_thread_activity(child, store, unread_threads) {
                    best = Some(match best {
                        Some(cur) => cur.min(badge),
                        None => badge,
                    });
                }
                stack.push(child.id.as_str());
            }
        }
    }
    (best, latest_ms)
}

fn collect_remote_subtree_activity(
    root: &RemoteThreadSummary,
    children_by_parent: &BTreeMap<&str, Vec<&RemoteThreadSummary>>,
    unread_threads: &BTreeMap<String, TurnOutcome>,
) -> (Option<ActiveSessionBadge>, i64) {
    let mut best = classify_remote_thread_activity(root, unread_threads);
    let mut latest_ms = root.updated_at_ms;
    let mut stack = vec![root.thread_id.as_str()];
    let mut seen = BTreeSet::new();
    seen.insert(root.thread_id.as_str());

    while let Some(pid) = stack.pop() {
        if let Some(children) = children_by_parent.get(pid) {
            for &child in children {
                if !seen.insert(child.thread_id.as_str()) {
                    continue;
                }
                latest_ms = latest_ms.max(child.updated_at_ms);
                if let Some(badge) = classify_remote_thread_activity(child, unread_threads) {
                    best = Some(match best {
                        Some(cur) => cur.min(badge),
                        None => badge,
                    });
                }
                stack.push(child.thread_id.as_str());
            }
        }
    }
    (best, latest_ms)
}

fn partition_local_pinned_threads<'a>(
    threads: &[&'a ThreadSummary],
    pinned_threads: &BTreeSet<String>,
    detached_threads: &BTreeSet<String>,
) -> (Vec<&'a ThreadSummary>, Vec<&'a ThreadSummary>) {
    if pinned_threads.is_empty() || threads.is_empty() {
        return (Vec::new(), threads.to_vec());
    }
    let present_ids: BTreeSet<&str> = threads.iter().map(|t| t.id.as_str()).collect();
    let mut effective_parent: BTreeMap<&str, &str> = BTreeMap::new();
    for &t in threads {
        if detached_threads.contains(&local_thread_pref_key(&t.id)) {
            continue;
        }
        if let Some(pid) = t
            .parent_thread_id
            .as_deref()
            .map(str::trim)
            .filter(|pid| !pid.is_empty() && *pid != t.id.as_str() && present_ids.contains(pid))
        {
            effective_parent.insert(t.id.as_str(), pid);
        }
    }

    let mut pinned_subset = Vec::new();
    let mut normal_subset = Vec::new();
    for &t in threads {
        let mut cursor = Some(t.id.as_str());
        let mut seen = BTreeSet::new();
        let mut in_pinned = false;
        while let Some(id) = cursor {
            if !seen.insert(id) {
                break;
            }
            if pinned_threads.contains(&local_thread_pref_key(id)) {
                in_pinned = true;
                break;
            }
            cursor = effective_parent.get(id).copied();
        }
        if in_pinned {
            pinned_subset.push(t);
        } else {
            normal_subset.push(t);
        }
    }
    (pinned_subset, normal_subset)
}

fn partition_remote_pinned_threads<'a>(
    threads: &[&'a RemoteThreadSummary],
    host_id: &str,
    pinned_threads: &BTreeSet<String>,
    detached_threads: &BTreeSet<String>,
) -> (Vec<&'a RemoteThreadSummary>, Vec<&'a RemoteThreadSummary>) {
    if pinned_threads.is_empty() || threads.is_empty() {
        return (Vec::new(), threads.to_vec());
    }
    let present_ids: BTreeSet<&str> = threads.iter().map(|t| t.thread_id.as_str()).collect();
    let mut effective_parent: BTreeMap<&str, &str> = BTreeMap::new();
    for &rt in threads {
        if detached_threads.contains(&remote_thread_pref_key(host_id, &rt.thread_id)) {
            continue;
        }
        if let Some(pid) = rt.parent_thread_id.as_deref().map(str::trim).filter(|pid| {
            !pid.is_empty() && *pid != rt.thread_id.as_str() && present_ids.contains(pid)
        }) {
            effective_parent.insert(rt.thread_id.as_str(), pid);
        }
    }

    let mut pinned_subset = Vec::new();
    let mut normal_subset = Vec::new();
    for &rt in threads {
        let mut cursor = Some(rt.thread_id.as_str());
        let mut seen = BTreeSet::new();
        let mut in_pinned = false;
        while let Some(id) = cursor {
            if !seen.insert(id) {
                break;
            }
            if pinned_threads.contains(&remote_thread_pref_key(host_id, id)) {
                in_pinned = true;
                break;
            }
            cursor = effective_parent.get(id).copied();
        }
        if in_pinned {
            pinned_subset.push(rt);
        } else {
            normal_subset.push(rt);
        }
    }
    (pinned_subset, normal_subset)
}

fn build_local_workspace_family_entries<'a>(
    store: &'a WorkbenchStore,
    workspace: &'a WorkspaceProject,
    threads: &[&'a ThreadSummary],
    collapsed_parents: &BTreeSet<String>,
    detached_threads: &BTreeSet<String>,
    unread_threads: &BTreeMap<String, TurnOutcome>,
) -> Vec<SidebarLocalFamilyEntry<'a>> {
    if threads.is_empty() {
        return Vec::new();
    }
    let present_ids: BTreeSet<&str> = threads.iter().map(|t| t.id.as_str()).collect();
    let mut children_by_parent: BTreeMap<&str, Vec<&ThreadSummary>> = BTreeMap::new();
    for &thread in threads {
        if detached_threads.contains(&local_thread_pref_key(&thread.id)) {
            continue;
        }
        if let Some(pid) = thread
            .parent_thread_id
            .as_deref()
            .map(str::trim)
            .filter(|pid| {
                !pid.is_empty() && *pid != thread.id.as_str() && present_ids.contains(pid)
            })
        {
            children_by_parent.entry(pid).or_default().push(thread);
        }
    }

    let tree_nodes = build_sidebar_thread_tree_with_unread(
        threads,
        collapsed_parents,
        detached_threads,
        unread_threads,
    );
    let mut entries: Vec<SidebarLocalFamilyEntry<'a>> = group_sidebar_thread_families(tree_nodes)
        .into_iter()
        .map(|family| {
            let (mut activity, latest_activity_ms) = collect_local_subtree_activity(
                family.root.thread,
                &children_by_parent,
                store,
                unread_threads,
            );
            if family.root.pending_descendant_count > 0 {
                activity = Some(ActiveSessionBadge::PendingApproval);
            } else if family.root.running_descendant_count > 0 {
                activity = Some(match activity {
                    Some(cur) => cur.min(ActiveSessionBadge::Running),
                    None => ActiveSessionBadge::Running,
                });
            }
            SidebarLocalFamilyEntry {
                workspace_id: workspace.id.as_str(),
                workspace_name: workspace.name.as_str(),
                family,
                activity,
                latest_activity_ms,
            }
        })
        .collect();
    entries.sort_by(|a, b| {
        b.latest_activity_ms
            .cmp(&a.latest_activity_ms)
            .then_with(|| a.family.root.thread.id.cmp(&b.family.root.thread.id))
    });
    entries
}

#[allow(clippy::too_many_arguments)]
fn build_remote_workspace_family_entries<'a>(
    host_id: &'a str,
    host_display_name: &str,
    peer_status: PeerConnectionStatus,
    transport: PeerTransportKind,
    shared_workspace_id: &'a str,
    threads: &[&'a RemoteThreadSummary],
    collapsed_parents: &BTreeSet<String>,
    detached_threads: &BTreeSet<String>,
    unread_threads: &BTreeMap<String, TurnOutcome>,
) -> Vec<SidebarRemoteWorkspaceFamilyEntry<'a>> {
    if threads.is_empty() {
        return Vec::new();
    }
    let present_ids: BTreeSet<&str> = threads.iter().map(|t| t.thread_id.as_str()).collect();
    let mut children_by_parent: BTreeMap<&str, Vec<&RemoteThreadSummary>> = BTreeMap::new();
    for &rt in threads {
        if detached_threads.contains(&remote_thread_pref_key(host_id, &rt.thread_id)) {
            continue;
        }
        if let Some(pid) = rt.parent_thread_id.as_deref().map(str::trim).filter(|pid| {
            !pid.is_empty() && *pid != rt.thread_id.as_str() && present_ids.contains(pid)
        }) {
            children_by_parent.entry(pid).or_default().push(rt);
        }
    }

    let nodes = build_sidebar_remote_thread_tree_with_unread(
        threads,
        host_id,
        collapsed_parents,
        detached_threads,
        unread_threads,
    );
    let mut entries: Vec<SidebarRemoteWorkspaceFamilyEntry<'a>> =
        group_sidebar_remote_thread_families(nodes)
            .into_iter()
            .map(|(root, descendants)| {
                let (mut activity, latest_activity_ms) = collect_remote_subtree_activity(
                    root.remote,
                    &children_by_parent,
                    unread_threads,
                );
                if root.pending_descendant_count > 0 {
                    activity = Some(ActiveSessionBadge::PendingApproval);
                } else if root.running_descendant_count > 0 {
                    activity = Some(match activity {
                        Some(cur) => cur.min(ActiveSessionBadge::Running),
                        None => ActiveSessionBadge::Running,
                    });
                }
                SidebarRemoteWorkspaceFamilyEntry {
                    host_id,
                    host_display_name: host_display_name.to_owned(),
                    peer_status,
                    transport,
                    shared_workspace_id,
                    family: SidebarRemoteThreadFamily {
                        root,
                        descendants,
                        latest_activity_ms,
                    },
                    activity,
                }
            })
            .collect();
    entries.sort_by(|a, b| {
        b.family
            .latest_activity_ms
            .cmp(&a.family.latest_activity_ms)
            .then_with(|| {
                a.family
                    .root
                    .remote
                    .thread_id
                    .cmp(&b.family.root.remote.thread_id)
            })
    });
    entries
}

/// Projects the full left sidebar (`WO-018`, `WO-029`, `WO-206`): pinned sessions + local & remote workspaces.
#[allow(clippy::too_many_arguments)]
pub fn build_sidebar_projection_with_unread<'a>(
    store: &'a WorkbenchStore,
    collapsed_parents: &BTreeSet<String>,
    host_filter: &SidebarHostFilter,
    pinned_threads: &BTreeSet<String>,
    detached_threads: &BTreeSet<String>,
    hidden_workspaces: &BTreeSet<String>,
    unread_threads: &BTreeMap<String, TurnOutcome>,
    query_override: Option<&str>,
    inbox_only_override: Option<bool>,
) -> SidebarProjection<'a> {
    build_sidebar_projection_with_sqlite_search(
        store,
        collapsed_parents,
        host_filter,
        pinned_threads,
        detached_threads,
        hidden_workspaces,
        unread_threads,
        query_override,
        inbox_only_override,
        store.sqlite_search_result_ids.is_some(),
    )
}

/// Projects the full left sidebar with explicit `use_sqlite_search_results` gating (`P1-2`).
#[allow(clippy::too_many_arguments)]
pub fn build_sidebar_projection_with_sqlite_search<'a>(
    store: &'a WorkbenchStore,
    collapsed_parents: &BTreeSet<String>,
    host_filter: &SidebarHostFilter,
    pinned_threads: &BTreeSet<String>,
    detached_threads: &BTreeSet<String>,
    hidden_workspaces: &BTreeSet<String>,
    unread_threads: &BTreeMap<String, TurnOutcome>,
    query_override: Option<&str>,
    inbox_only_override: Option<bool>,
    use_sqlite_search_results: bool,
) -> SidebarProjection<'a> {
    let effective_filter = resolve_sidebar_host_filter(host_filter, &store.paired_peers);
    let include_local = matches!(
        effective_filter,
        SidebarHostFilter::Local | SidebarHostFilter::All
    );
    let raw_query = query_override.unwrap_or(&store.filter.search_query);
    let active_only = inbox_only_override.unwrap_or(store.filter.inbox_only);

    let mut pinned_entries: Vec<SidebarPinnedEntry<'a>> = Vec::new();
    let mut local_sections: Vec<SidebarWorkspaceSection<'a>> = Vec::new();
    let mut remote_sections: Vec<SidebarRemoteWorkspaceSection<'a>> = Vec::new();

    if include_local {
        let groups = sidebar_workspace_groups_with_sqlite_mode(
            store,
            query_override,
            inbox_only_override,
            use_sqlite_search_results,
        );
        for group in groups {
            if hidden_workspaces.contains(&group.workspace.id) {
                continue;
            }
            let total_thread_count = group.threads.len();
            let unread_thread_keys: Vec<String> = group
                .threads
                .iter()
                .map(|t| local_thread_pref_key(&t.id))
                .filter(|k| unread_threads.contains_key(k))
                .collect();
            let (pinned_subset, normal_subset) =
                partition_local_pinned_threads(&group.threads, pinned_threads, detached_threads);
            let pinned_thread_count = pinned_subset.len();
            let pinned_families = build_local_workspace_family_entries(
                store,
                group.workspace,
                &pinned_subset,
                collapsed_parents,
                detached_threads,
                unread_threads,
            );
            let pinned_root_count = pinned_families.len();
            for entry in pinned_families {
                pinned_entries.push(SidebarPinnedEntry::Local(entry));
            }
            let normal_families = build_local_workspace_family_entries(
                store,
                group.workspace,
                &normal_subset,
                collapsed_parents,
                detached_threads,
                unread_threads,
            );
            local_sections.push(SidebarWorkspaceSection::Local(
                SidebarLocalWorkspaceSection {
                    workspace: group.workspace,
                    families: normal_families,
                    total_thread_count,
                    pinned_thread_count,
                    pinned_root_count,
                    unread_thread_keys,
                },
            ));
        }
    }

    // Remote hosts
    for peer in &store.paired_peers {
        if peer.revoked {
            continue;
        }
        let include_peer = match &effective_filter {
            SidebarHostFilter::Local => false,
            SidebarHostFilter::All => true,
            SidebarHostFilter::Remote(target) => target == &peer.host_id,
        };
        if !include_peer {
            continue;
        }
        let Some(host_state) = store.remote_host_states.get(&peer.host_id) else {
            continue;
        };
        let status = store.peer_connection_status(peer);
        let transport = store.peer_transport_kind(peer);
        let host_display_name = store.peer_display_name(&peer.host_id);
        let sw_names: BTreeMap<&str, &str> = host_state
            .shared_workspaces
            .iter()
            .map(|sw| (sw.shared_workspace_id.as_str(), sw.name.as_str()))
            .collect();

        let filtered_threads: Vec<&RemoteThreadSummary> = if active_only {
            let all_refs: Vec<&RemoteThreadSummary> = host_state.threads.iter().collect();
            let needle = raw_query.trim().to_lowercase();
            retain_active_threads_with_ancestors(
                &all_refs,
                |t| t.thread_id.as_str(),
                |t| t.parent_thread_id.as_deref(),
                is_remote_thread_active_for_filter,
                |t| {
                    needle.is_empty()
                        || t.title.to_lowercase().contains(&needle)
                        || t.shared_workspace_id.to_lowercase().contains(&needle)
                },
            )
        } else {
            filter_remote_threads(&host_state.threads, raw_query)
        };

        let mut by_sw: BTreeMap<String, Vec<&RemoteThreadSummary>> = BTreeMap::new();
        for sw in &host_state.shared_workspaces {
            by_sw.entry(sw.shared_workspace_id.clone()).or_default();
        }
        for &rt in &filtered_threads {
            by_sw
                .entry(rt.shared_workspace_id.clone())
                .or_default()
                .push(rt);
        }

        // Synthesize unloaded pending remote entries
        let loaded_ids: BTreeSet<&str> = host_state
            .threads
            .iter()
            .map(|t| t.thread_id.as_str())
            .collect();
        let mut pending_by_sw: BTreeMap<String, Vec<SidebarRemotePendingEntry>> = BTreeMap::new();
        let mut grouped_pending: BTreeMap<(&str, &str), SidebarRemotePendingEntry> =
            BTreeMap::new();
        for item in &host_state.pending_interactions {
            if loaded_ids.contains(item.thread_id.as_str()) {
                continue;
            }
            let key = (item.shared_workspace_id.as_str(), item.thread_id.as_str());
            grouped_pending
                .entry(key)
                .and_modify(|e| {
                    e.pending_count += 1;
                    e.updated_at_ms = e.updated_at_ms.max(item.updated_at_ms);
                })
                .or_insert_with(|| SidebarRemotePendingEntry {
                    host_id: peer.host_id.clone(),
                    host_display_name: host_display_name.clone(),
                    peer_status: status,
                    transport,
                    shared_workspace_id: item.shared_workspace_id.clone(),
                    thread_id: item.thread_id.clone(),
                    thread_title: item.thread_title.clone(),
                    harness: item.harness,
                    first_interaction_id: item.interaction_id.clone(),
                    first_summary: item.summary.clone(),
                    pending_count: 1,
                    updated_at_ms: item.updated_at_ms,
                });
        }
        for (_, entry) in grouped_pending {
            by_sw.entry(entry.shared_workspace_id.clone()).or_default();
            pending_by_sw
                .entry(entry.shared_workspace_id.clone())
                .or_default()
                .push(entry);
        }

        for (sw_id, sw_threads) in by_sw {
            let total_thread_count = sw_threads.len();
            let unread_thread_keys: Vec<String> = sw_threads
                .iter()
                .map(|t| remote_thread_pref_key(&peer.host_id, &t.thread_id))
                .filter(|k| unread_threads.contains_key(k))
                .collect();
            let (pinned_subset, normal_subset) = partition_remote_pinned_threads(
                &sw_threads,
                &peer.host_id,
                pinned_threads,
                detached_threads,
            );
            let pinned_thread_count = pinned_subset.len();
            let sw_id_ref = host_state
                .shared_workspaces
                .iter()
                .find(|s| s.shared_workspace_id == sw_id)
                .map(|s| s.shared_workspace_id.as_str())
                .or_else(|| sw_threads.first().map(|t| t.shared_workspace_id.as_str()))
                .unwrap_or("");
            let pinned_families = build_remote_workspace_family_entries(
                peer.host_id.as_str(),
                &host_display_name,
                status,
                transport,
                sw_id_ref,
                &pinned_subset,
                collapsed_parents,
                detached_threads,
                unread_threads,
            );
            for entry in pinned_families {
                pinned_entries.push(SidebarPinnedEntry::Remote(entry));
            }
            let normal_families = build_remote_workspace_family_entries(
                peer.host_id.as_str(),
                &host_display_name,
                status,
                transport,
                sw_id_ref,
                &normal_subset,
                collapsed_parents,
                detached_threads,
                unread_threads,
            );

            let mut normal_pending = Vec::new();
            for p_entry in pending_by_sw.remove(&sw_id).unwrap_or_default() {
                if pinned_threads.contains(&remote_thread_pref_key(
                    &p_entry.host_id,
                    &p_entry.thread_id,
                )) {
                    pinned_entries.push(SidebarPinnedEntry::RemotePending(p_entry));
                } else {
                    normal_pending.push(p_entry);
                }
            }
            let latest_activity_ms = normal_families
                .iter()
                .map(|f| f.family.latest_activity_ms)
                .chain(normal_pending.iter().map(|p| p.updated_at_ms))
                .max()
                .unwrap_or(0);
            let workspace_name = sw_names
                .get(sw_id.as_str())
                .copied()
                .filter(|n| !n.trim().is_empty())
                .unwrap_or(sw_id.as_str())
                .to_owned();

            remote_sections.push(SidebarRemoteWorkspaceSection {
                host_id: peer.host_id.as_str(),
                host_display_name: host_display_name.clone(),
                peer_status: status,
                transport,
                shared_workspace_id: sw_id,
                workspace_name,
                families: normal_families,
                pending_unloaded: normal_pending,
                total_thread_count,
                pinned_thread_count,
                latest_activity_ms,
                unread_thread_keys,
            });
        }
    }

    pinned_entries.sort_by(|a, b| {
        b.sort_timestamp_ms()
            .cmp(&a.sort_timestamp_ms())
            .then_with(|| a.sort_tiebreak_key().cmp(&b.sort_tiebreak_key()))
    });

    let mut workspaces = local_sections;
    for sec in remote_sections {
        workspaces.push(SidebarWorkspaceSection::Remote(sec));
    }

    SidebarProjection {
        effective_filter,
        pinned_entries,
        workspaces,
    }
}

/// Returns `true` when a local workspace root family must stay visible past the 5-row fold cap.
pub fn is_local_family_protected(
    entry: &SidebarLocalFamilyEntry<'_>,
    store: &WorkbenchStore,
) -> bool {
    let root_id = entry.family.root.thread.id.as_str();
    let is_selected = store.active_remote_thread.is_none()
        && store.active_thread_id.as_deref().is_some_and(|active_id| {
            active_id == root_id
                || entry
                    .family
                    .descendants
                    .iter()
                    .any(|d| d.thread.id == active_id)
        });
    let is_running_or_pending =
        matches!(
            entry.activity,
            Some(ActiveSessionBadge::PendingApproval | ActiveSessionBadge::Running)
        ) || is_local_thread_active_for_filter(entry.family.root.thread, store);
    is_selected || is_running_or_pending
}

/// Renders a compact floating drag preview pill following the pointer (`WO-206`).
pub fn render_thread_drag_preview(
    theme: &NshTheme,
    reference: &ThreadReference,
    host_label: Option<&str>,
) -> AnyElement {
    let ui_font = px(theme.typo.ui_sm_size.max(15.));
    let icon = SidebarHarnessIcon::from_harness_and_model(reference.harness, None);
    let title = strip_sidebar_markdown_bold(&reference.title);

    view()
        .test_id("sidebar-thread-drag-preview")
        .max_w(px(240.))
        .px(px(10.))
        .py(px(6.))
        .rounded(theme.r_control)
        .bg(theme.floating)
        .border_1()
        .border_color(theme.brand.opacity(0.55))
        .shadow(theme.sh_floating.clone())
        .flex()
        .flex_row()
        .items_center()
        .gap(px(6.))
        .child(
            text(SharedString::from(icon.glyph()))
                .text_size(ui_font)
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(icon.color(theme.mode)),
        )
        .child(
            text(SharedString::from(title))
                .text_size(ui_font)
                .font_weight(FontWeight::MEDIUM)
                .text_color(theme.text)
                .truncate(),
        )
        .when_some(host_label, |el, host| {
            el.child(
                text(SharedString::from(host.to_owned()))
                    .text_size(ui_font)
                    .text_color(theme.text_faint)
                    .whitespace_nowrap(),
            )
        })
        .into_element()
}

/// Builds a typed `SearchThreads` intent scoped strictly to `SearchConsumer::Sidebar` with
/// positive `page_size` (`R2-04`, `AUDIT_REPORT_R4 §4`).
pub fn build_sidebar_search_intent(query: String, inbox_only: bool, page: usize) -> UiIntent {
    UiIntent::SearchThreads {
        consumer: SearchConsumer::Sidebar,
        query,
        inbox_only,
        page,
        page_size: DEFAULT_THREAD_SEARCH_PAGE_SIZE.max(1),
    }
}

/// Renders the sidebar top search & quick-action bar (`SearchConsumer::Sidebar` isolated).
pub fn render_search_bar(
    cx: &FeatureCtx,
    state: &Rc<SidebarState>,
    theme: &NshTheme,
    focus_ref: Option<ElementRef>,
    in_narrow_drawer: bool,
) -> AnyElement {
    let ui_font = px(theme.typo.ui_sm_size.max(15.));
    let hover_bg = theme.hover;
    let r_control = theme.r_control;
    let query_sig = state.search_query;
    let inbox_only = state.inbox_only.get();

    let state_change = Rc::clone(state);
    let cx_change = cx.clone();

    let state_clear = Rc::clone(state);
    let cx_clear = cx.clone();

    let state_inbox = Rc::clone(state);
    let cx_inbox = cx.clone();

    let cx_new = cx.clone();
    let cx_ws = cx.clone();

    let current_query = query_sig.get();
    let has_query = !current_query.trim().is_empty();

    let mut search_input = input()
        .test_id(if in_narrow_drawer {
            "sidebar-narrow-search-input"
        } else {
            "sidebar-search-input"
        })
        .flex_1()
        .min_w(px(0.))
        .h(px(30.))
        .px(px(6.))
        .text_size(ui_font)
        .text_color(theme.text)
        .placeholder("搜索会话…")
        .placeholder_color(theme.text_faint)
        .value(query_sig)
        .on_change(move |next: &str| {
            let next_str = next.to_owned();
            state_change.search_query.set(next_str.clone());
            let inbox = state_change.inbox_only.get_untracked();
            cx_change.dispatch(build_sidebar_search_intent(next_str, inbox, 0));
        });
    if let Some(handle) = focus_ref {
        search_input = search_input.element_ref(&handle);
    }

    view()
        .test_id(if in_narrow_drawer {
            "sidebar-narrow-toolbar"
        } else {
            "sidebar-toolbar"
        })
        .w_full()
        .px(px(8.))
        .py(px(8.))
        .border_b_1()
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
                .gap(px(4.))
                .child(
                    view()
                        .flex_1()
                        .min_w(px(0.))
                        .h(px(32.))
                        .px(px(6.))
                        .rounded(r_control)
                        .bg(theme.inset)
                        .border_1()
                        .border_color(theme.line)
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(4.))
                        .child(search_input)
                        .when(has_query, |box_el| {
                            box_el.child(with_neutral_focus(
                                view()
                                    .test_id("sidebar-search-clear")
                                    .w(px(24.))
                                    .h(px(24.))
                                    .rounded(theme.r_chip)
                                    .cursor_pointer()
                                    .hover(move |s| s.bg(hover_bg))
                                    .on_press(move || {
                                        state_clear.search_query.set(String::new());
                                        let inbox = state_clear.inbox_only.get_untracked();
                                        cx_clear.dispatch(build_sidebar_search_intent(
                                            String::new(),
                                            inbox,
                                            0,
                                        ));
                                    })
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .child(
                                        text("×").text_size(ui_font).text_color(theme.text_muted),
                                    ),
                                theme,
                            ))
                        }),
                ),
        )
        .child(
            view()
                .w_full()
                .flex()
                .flex_row()
                .items_center()
                .justify_between()
                .gap(px(4.))
                .child(with_neutral_focus(
                    view()
                        .test_id("sidebar-filter-active-toggle")
                        .h(px(28.))
                        .px(px(8.))
                        .rounded(r_control)
                        .bg(if inbox_only {
                            theme.accent_soft
                        } else {
                            Hsla::transparent_black()
                        })
                        .border_1()
                        .border_color(if inbox_only {
                            theme.brand.opacity(0.4)
                        } else {
                            theme.line
                        })
                        .cursor_pointer()
                        .hover(move |s| s.bg(hover_bg))
                        .on_press(move || {
                            let next = !inbox_only;
                            state_inbox.inbox_only.set(next);
                            let q = state_inbox.search_query.get_untracked();
                            cx_inbox.dispatch(build_sidebar_search_intent(q, next, 0));
                        })
                        .flex()
                        .items_center()
                        .child(text("仅活跃").text_size(ui_font).text_color(if inbox_only {
                            theme.accent_ink
                        } else {
                            theme.text_muted
                        })),
                    theme,
                ))
                .child(
                    view()
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(4.))
                        .child(with_neutral_focus(
                            view()
                                .test_id("sidebar-add-workspace-btn")
                                .h(px(28.))
                                .px(px(8.))
                                .rounded(r_control)
                                .border_1()
                                .border_color(theme.line)
                                .cursor_pointer()
                                .hover(move |s| s.bg(hover_bg))
                                .on_press(move || {
                                    cx_ws.dispatch(UiIntent::OpenWorkspacePicker);
                                })
                                .flex()
                                .items_center()
                                .child(
                                    text("+ 工作区")
                                        .text_size(ui_font)
                                        .text_color(theme.text_muted),
                                ),
                            theme,
                        ))
                        .child(with_neutral_focus(
                            view()
                                .test_id("sidebar-new-thread-btn")
                                .h(px(28.))
                                .px(px(8.))
                                .rounded(r_control)
                                .bg(theme.panel)
                                .border_1()
                                .border_color(theme.line_strong)
                                .cursor_pointer()
                                .hover(move |s| s.bg(hover_bg))
                                .on_press(move || {
                                    cx_new.dispatch(UiIntent::OpenNewThreadMenu);
                                })
                                .flex()
                                .items_center()
                                .child(
                                    text("+ 新会话")
                                        .text_size(ui_font)
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(theme.text),
                                ),
                            theme,
                        )),
                ),
        )
        .into_element()
}

/// Renders the trailing status badge for a thread row (`>= px(15.)` text, fine-grained B4 running glint).
fn render_row_status_badge(
    state: &Rc<SidebarState>,
    theme: &NshTheme,
    status: SidebarRowStatus,
    offline: bool,
) -> Option<AnyElement> {
    let ui_font = px(theme.typo.ui_sm_size.max(15.));
    match status {
        SidebarRowStatus::Pending { count } => Some(
            text(SharedString::from(if count > 1 {
                format!("!{count}")
            } else {
                "!".to_owned()
            }))
            .text_size(ui_font)
            .font_weight(FontWeight::BOLD)
            .text_color(if offline {
                theme.text_ghost
            } else {
                theme.signal_pending_ink
            })
            .into_element(),
        ),
        SidebarRowStatus::Running => Some(render_reactive_doing_glint(state, theme, offline)),
        SidebarRowStatus::UnreadFailed => Some(
            view()
                .size(px(10.))
                .rounded_full()
                .bg(if offline { theme.text_ghost } else { theme.bad })
                .into_element(),
        ),
        SidebarRowStatus::UnreadDone => Some(
            view()
                .size(px(8.))
                .rounded_full()
                .bg(if offline {
                    theme.text_ghost
                } else {
                    v7_blue_tint(theme.mode)
                })
                .into_element(),
        ),
        SidebarRowStatus::ReadFailed => Some(
            text("×")
                .text_size(ui_font)
                .text_color(theme.bad.opacity(0.65))
                .into_element(),
        ),
        SidebarRowStatus::ReadDoneChild => Some(
            text("✓")
                .text_size(ui_font)
                .text_color(theme.text_faint)
                .into_element(),
        ),
        SidebarRowStatus::Idle => None,
    }
}

/// Renders the collapsed-parent descendant summary chip (`{unread}/{read}` or progress bucket).
fn render_descendant_summary_chip(
    theme: &NshTheme,
    total: usize,
    pending: usize,
    running: usize,
    failed: usize,
    unread: usize,
    offline: bool,
) -> Option<AnyElement> {
    if total == 0 {
        return None;
    }
    let ui_font = px(theme.typo.ui_sm_size.max(15.));
    let label = if pending > 0 {
        format!("!{pending}/{total}")
    } else if running > 0 {
        format!("●{running}/{total}")
    } else if failed > 0 {
        format!("×{failed}/{total}")
    } else if unread > 0 {
        format!("{unread}/{}", total.saturating_sub(unread))
    } else {
        format!("{total}")
    };
    let ink = if offline {
        theme.text_ghost
    } else if pending > 0 {
        theme.signal_pending_ink
    } else if running > 0 {
        theme.signal_running_ink
    } else if failed > 0 {
        theme.bad_ink
    } else if unread > 0 {
        v7_blue_tint(theme.mode)
    } else {
        theme.text_faint
    };

    Some(
        view()
            .px(px(6.))
            .h(px(22.))
            .rounded(theme.r_chip)
            .bg(theme.inset)
            .border_1()
            .border_color(theme.line)
            .flex()
            .items_center()
            .child(
                text(SharedString::from(label))
                    .text_size(ui_font)
                    .text_color(ink)
                    .whitespace_nowrap(),
            )
            .into_element(),
    )
}

/// Renders one local thread row (root or descendant) with guide rails, drag source, and context menu.
#[allow(clippy::too_many_arguments)]
fn render_local_node_row(
    cx: &FeatureCtx,
    state: &Rc<SidebarState>,
    theme: &NshTheme,
    store: &WorkbenchStore,
    node: &SidebarTreeNode<'_>,
    unread_threads: &BTreeMap<String, TurnOutcome>,
    unread_descendant_keys: Vec<String>,
    authoritative_descendants: Option<usize>,
    in_narrow_drawer: bool,
) -> AnyElement {
    let ui_font = px(theme.typo.ui_sm_size.max(15.));
    let hover_bg = theme.hover;
    let r_control = theme.r_control;
    let active_sig = cx.store.signals.active_thread.get();
    let is_selected = active_sig.remote_thread_id.is_none()
        && active_sig.local_thread_id.as_deref() == Some(node.thread.id.as_str());

    let pref_key = local_thread_pref_key(&node.thread.id);
    let unread = unread_threads.get(&pref_key).copied();
    let is_running = local_thread_is_running(node.thread, store);
    let has_pending = node.thread.has_pending_interactions()
        || node.thread.state == ThreadRunState::NeedsAttention;
    let is_failed = node.thread.delegation_phase == Some(DelegationPhase::Failed);
    let is_done = node.thread.state == ThreadRunState::Completed
        || node.thread.delegation_phase == Some(DelegationPhase::Succeeded);
    let status = resolve_row_status(
        has_pending,
        node.thread.pending_interactions.len(),
        is_running,
        unread,
        is_failed,
        is_done,
        node.depth > 0,
    );
    let attention = row_title_needs_attention(status, unread);

    let geom = if node.depth > 0 {
        Some(compute_descendant_row_geometry(
            node.depth,
            &node.ancestor_continuations,
        ))
    } else {
        None
    };
    let left_pad = match &geom {
        Some(g) => 16.0 + g.extra_indent_px,
        None => 6.0,
    };

    let reference = node.thread.to_reference();
    let preview = render_thread_drag_preview(theme, &reference, None);
    let icon = SidebarHarnessIcon::from_harness_and_model(
        node.thread.harness,
        node.thread.model_id.as_deref(),
    );
    let title_clean = strip_sidebar_markdown_bold(&node.thread.title);
    let total_desc = authoritative_descendants
        .unwrap_or(node.descendant_count)
        .max(node.descendant_count);

    let cx_click = cx.clone();
    let tid_click = node.thread.id.clone();

    let state_ctx = Rc::clone(state);
    let store_ctx = Rc::clone(&cx.store);
    let ref_ctx = reference.clone();
    let has_parent = node.thread.is_child_thread();

    let chevron_el: AnyElement = if node.child_count > 0 {
        let state_col = Rc::clone(state);
        let pid = node.thread.id.clone();
        let is_col = node.collapsed;
        with_neutral_focus(
            view()
                .test_id(&format!("sidebar-parent-toggle-{}", node.thread.id))
                .w(px(20.))
                .h(px(24.))
                .rounded(theme.r_chip)
                .cursor_pointer()
                .hover(move |s| s.bg(hover_bg))
                .on_press(move || {
                    state_col.toggle_parent_collapsed(&pid);
                })
                .flex()
                .items_center()
                .justify_center()
                .child(
                    text(if is_col { "▸" } else { "▾" })
                        .text_size(ui_font)
                        .text_color(theme.text_faint),
                ),
            theme,
        )
        .into_element()
    } else {
        view().w(px(20.)).h(px(24.)).flex_shrink_0().into_element()
    };

    let depth_badge = geom.as_ref().and_then(|g| g.depth_badge.clone());
    let chip = if node.collapsed || node.child_count > 0 {
        render_descendant_summary_chip(
            theme,
            total_desc,
            node.pending_descendant_count,
            node.running_descendant_count,
            node.failed_descendant_count,
            node.unread_descendant_count,
            false,
        )
    } else {
        None
    };
    let trailing_status = render_row_status_badge(state, theme, status, false);

    let mut row_outer = view().relative().w_full().flex().flex_row().items_center();

    // Render vertical guide lines for depth >= 1
    if let Some(ref g) = geom {
        row_outer = row_outer.child(
            view()
                .absolute()
                .left(px(12.))
                .top(px(0.))
                .bottom(px(0.))
                .w(px(1.))
                .bg(theme.line),
        );
        for &rail_x in &g.continuation_rail_xs {
            row_outer = row_outer.child(
                view()
                    .absolute()
                    .left(px(12. + rail_x))
                    .top(px(0.))
                    .bottom(px(0.))
                    .w(px(1.))
                    .bg(theme.line),
            );
        }
        if let Some(bx) = g.branch_rail_x {
            row_outer = row_outer.child(
                view()
                    .absolute()
                    .left(px(12. + bx))
                    .top(px(0.))
                    .bottom(if node.is_last_sibling {
                        px(16.)
                    } else {
                        px(0.)
                    })
                    .w(px(1.))
                    .bg(theme.line_strong),
            );
        }
    }

    let row_btn = with_neutral_focus(
        view()
            .test_id(&format!("sidebar-thread-local-{}", node.thread.id))
            .w_full()
            .min_h(px(32.))
            .pl(px(left_pad))
            .pr(px(8.))
            .py(px(3.))
            .rounded(r_control)
            .bg(if is_selected {
                theme.active
            } else {
                Hsla::transparent_black()
            })
            .cursor_pointer()
            .hover(move |s| s.bg(hover_bg))
            .drag_value(thread_drag_value(reference))
            .drag_preview(preview)
            .on_press(move || {
                cx_click.dispatch(UiIntent::SelectThread {
                    host_id: None,
                    shared_workspace_id: None,
                    thread_id: tid_click.clone(),
                    target_seq: None,
                });
                if in_narrow_drawer {
                    cx_click.dispatch(UiIntent::DismissOverlay(
                        OverlayDismissTarget::NarrowSidebarDrawer,
                    ));
                }
            })
            .on_context_menu(move |ev: &ContextMenuEvent| {
                state_ctx.open_thread_menu(
                    &store_ctx,
                    ThreadContextMenuState {
                        reference: ref_ctx.clone(),
                        has_parent_thread: has_parent,
                        unread_descendant_keys: unread_descendant_keys.clone(),
                        x: ev.page_position.x.0,
                        y: ev.page_position.y.0,
                    },
                );
            })
            .flex()
            .flex_row()
            .items_center()
            .gap(px(5.))
            .child(chevron_el)
            .child(
                text(SharedString::from(icon.glyph()))
                    .text_size(ui_font)
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(icon.color(theme.mode)),
            )
            .when_some(depth_badge, |el, badge| {
                el.child(
                    text(SharedString::from(badge))
                        .text_size(ui_font)
                        .text_color(theme.text_faint)
                        .whitespace_nowrap(),
                )
            })
            .child(
                view().flex_1().min_w(px(0.)).overflow_hidden().child(
                    text(SharedString::from(title_clean))
                        .text_size(ui_font)
                        .font_weight(if is_selected || attention {
                            FontWeight::SEMIBOLD
                        } else {
                            FontWeight::NORMAL
                        })
                        .text_color(if is_selected || attention {
                            theme.text
                        } else {
                            theme.text_muted
                        })
                        .truncate(),
                ),
            )
            .when_some(chip, |el, c| el.child(c))
            .when_some(trailing_status, |el, st| el.child(st)),
        theme,
    );

    row_outer.child(row_btn).into_element()
}

/// Renders one local thread family (root + smart-folded descendants up to 4+ levels).
#[allow(clippy::too_many_arguments)]
fn render_local_family_rows(
    cx: &FeatureCtx,
    state: &Rc<SidebarState>,
    theme: &NshTheme,
    store: &WorkbenchStore,
    family: &SidebarThreadFamily<'_>,
    unread_threads: &BTreeMap<String, TurnOutcome>,
    descendant_counts: &BTreeMap<String, usize>,
    in_narrow_drawer: bool,
) -> Vec<AnyElement> {
    let mut rows = Vec::with_capacity(1 + family.descendants.len() + 1);
    let unread_desc_keys: Vec<String> = family
        .descendants
        .iter()
        .map(|d| local_thread_pref_key(&d.thread.id))
        .filter(|k| unread_threads.contains_key(k))
        .collect();
    let root_auth_desc = descendant_counts.get(&family.root.thread.id).copied();

    rows.push(render_local_node_row(
        cx,
        state,
        theme,
        store,
        &family.root,
        unread_threads,
        unread_desc_keys,
        root_auth_desc,
        in_narrow_drawer,
    ));

    if family.descendants.is_empty() {
        return rows;
    }

    let parent_pref_key = local_thread_pref_key(&family.root.thread.id);
    let expanded_all = state
        .expanded_children_parents
        .get()
        .contains(&parent_pref_key);
    let active_sig = cx.store.signals.active_thread.get();

    let desc_flags: Vec<(usize, bool)> = family
        .descendants
        .iter()
        .map(|node| {
            let selected = active_sig.remote_thread_id.is_none()
                && active_sig.local_thread_id.as_deref() == Some(node.thread.id.as_str());
            let protected = selected
                || classify_local_thread_activity(node.thread, store, unread_threads).is_some();
            (node.depth, protected)
        })
        .collect();
    let slice = select_visible_children(&desc_flags, expanded_all);

    for idx in slice.visible_indices {
        let node = &family.descendants[idx];
        let auth_desc = descendant_counts.get(&node.thread.id).copied();
        rows.push(render_local_node_row(
            cx,
            state,
            theme,
            store,
            node,
            unread_threads,
            Vec::new(),
            auth_desc,
            in_narrow_drawer,
        ));
    }

    if slice.hidden_count > 0 || slice.can_collapse {
        let ui_font = px(theme.typo.ui_sm_size.max(15.));
        let hover_bg = theme.hover;
        let state_exp = Rc::clone(state);
        let key_exp = parent_pref_key;
        let label = if slice.hidden_count > 0 {
            format!("展开其余 {} 条子会话", slice.hidden_count)
        } else {
            "收起子会话".to_owned()
        };
        rows.push(
            with_neutral_focus(
                view()
                    .test_id(&format!("sidebar-children-fold-{}", family.root.thread.id))
                    .w_full()
                    .h(px(28.))
                    .pl(px(34.))
                    .pr(px(8.))
                    .rounded(theme.r_control)
                    .cursor_pointer()
                    .hover(move |s| s.bg(hover_bg))
                    .on_press(move || {
                        state_exp.toggle_parent_children_expanded(&key_exp);
                    })
                    .flex()
                    .items_center()
                    .child(
                        text(SharedString::from(label))
                            .text_size(ui_font)
                            .text_color(theme.text_faint),
                    ),
                theme,
            )
            .into_element(),
        );
    }

    rows
}

/// Renders one remote thread family (root + smart-folded descendants) for `peer_panel` & `pinned`.
#[allow(clippy::too_many_arguments)]
pub fn render_remote_family_rows(
    cx: &FeatureCtx,
    state: &Rc<SidebarState>,
    theme: &NshTheme,
    host_id: &str,
    host_display_name: &str,
    shared_workspace_id: &str,
    family: &SidebarRemoteThreadFamily<'_>,
    unread_threads: &BTreeMap<String, TurnOutcome>,
    offline: bool,
    in_narrow_drawer: bool,
) -> Vec<AnyElement> {
    let mut rows = Vec::with_capacity(1 + family.descendants.len() + 1);
    let unread_desc_keys: Vec<String> = family
        .descendants
        .iter()
        .map(|d| remote_thread_pref_key(host_id, &d.remote.thread_id))
        .filter(|k| unread_threads.contains_key(k))
        .collect();

    rows.push(render_remote_node_row(
        cx,
        state,
        theme,
        host_id,
        host_display_name,
        shared_workspace_id,
        &family.root,
        unread_threads,
        unread_desc_keys,
        offline,
        in_narrow_drawer,
    ));

    if family.descendants.is_empty() {
        return rows;
    }

    let parent_pref_key = remote_thread_pref_key(host_id, &family.root.remote.thread_id);
    let expanded_all = state
        .expanded_children_parents
        .get()
        .contains(&parent_pref_key);
    let active_sig = cx.store.signals.active_thread.get();
    let desc_flags: Vec<(usize, bool)> = family
        .descendants
        .iter()
        .map(|node| {
            let selected = active_sig.remote_host_id.as_deref() == Some(host_id)
                && active_sig.remote_thread_id.as_deref() == Some(node.remote.thread_id.as_str());
            let protected =
                selected || classify_remote_thread_activity(node.remote, unread_threads).is_some();
            (node.depth, protected)
        })
        .collect();
    let slice = select_visible_children(&desc_flags, expanded_all);

    for idx in slice.visible_indices {
        rows.push(render_remote_node_row(
            cx,
            state,
            theme,
            host_id,
            host_display_name,
            shared_workspace_id,
            &family.descendants[idx],
            unread_threads,
            Vec::new(),
            offline,
            in_narrow_drawer,
        ));
    }

    if slice.hidden_count > 0 || slice.can_collapse {
        let ui_font = px(theme.typo.ui_sm_size.max(15.));
        let hover_bg = theme.hover;
        let state_exp = Rc::clone(state);
        let key_exp = parent_pref_key;
        let label = if slice.hidden_count > 0 {
            format!("展开其余 {} 条远端子会话", slice.hidden_count)
        } else {
            "收起子会话".to_owned()
        };
        rows.push(
            with_neutral_focus(
                view()
                    .w_full()
                    .h(px(28.))
                    .pl(px(34.))
                    .pr(px(8.))
                    .rounded(theme.r_control)
                    .cursor_pointer()
                    .hover(move |s| s.bg(hover_bg))
                    .on_press(move || {
                        state_exp.toggle_parent_children_expanded(&key_exp);
                    })
                    .flex()
                    .items_center()
                    .child(
                        text(SharedString::from(label))
                            .text_size(ui_font)
                            .text_color(theme.text_faint),
                    ),
                theme,
            )
            .into_element(),
        );
    }

    rows
}

#[allow(clippy::too_many_arguments)]
fn render_remote_node_row(
    cx: &FeatureCtx,
    state: &Rc<SidebarState>,
    theme: &NshTheme,
    host_id: &str,
    host_display_name: &str,
    shared_workspace_id: &str,
    node: &SidebarRemoteTreeNode<'_>,
    unread_threads: &BTreeMap<String, TurnOutcome>,
    unread_descendant_keys: Vec<String>,
    offline: bool,
    in_narrow_drawer: bool,
) -> AnyElement {
    let ui_font = px(theme.typo.ui_sm_size.max(15.));
    let hover_bg = theme.hover;
    let r_control = theme.r_control;
    let active_sig = cx.store.signals.active_thread.get();
    let is_selected = active_sig.remote_host_id.as_deref() == Some(host_id)
        && active_sig.remote_thread_id.as_deref() == Some(node.remote.thread_id.as_str());

    let pref_key = remote_thread_pref_key(host_id, &node.remote.thread_id);
    let unread = unread_threads.get(&pref_key).copied();
    let has_pending = node.remote.pending_interaction_count > 0
        || node.remote.state == ThreadRunState::NeedsAttention;
    let is_running = node.remote.state.is_running()
        || matches!(
            node.remote.delegation_phase,
            Some(
                DelegationPhase::Registered
                    | DelegationPhase::Dispatching
                    | DelegationPhase::Accepted
            )
        );
    let is_failed = node.remote.delegation_phase == Some(DelegationPhase::Failed);
    let is_done = node.remote.state == ThreadRunState::Completed
        || node.remote.delegation_phase == Some(DelegationPhase::Succeeded);
    let status = resolve_row_status(
        has_pending,
        node.remote.pending_interaction_count,
        is_running,
        unread,
        is_failed,
        is_done,
        node.depth > 0,
    );
    let attention = row_title_needs_attention(status, unread);

    let geom = if node.depth > 0 {
        Some(compute_descendant_row_geometry(
            node.depth,
            &node.ancestor_continuations,
        ))
    } else {
        None
    };
    let left_pad = match &geom {
        Some(g) => 22.0 + g.extra_indent_px,
        None => 14.0,
    };

    let reference = ThreadReference::remote(
        host_id.to_owned(),
        node.remote.thread_id.clone(),
        node.remote.title.clone(),
        node.remote.harness,
    );
    let host_tag = format_short_host_tag(host_display_name);
    let preview = render_thread_drag_preview(theme, &reference, Some(&host_tag));
    let icon = SidebarHarnessIcon::from_harness_and_model(
        node.remote.harness,
        node.remote.model_id.as_deref(),
    );
    let title_clean = strip_sidebar_markdown_bold(&node.remote.title);

    let cx_click = cx.clone();
    let hid_click = host_id.to_owned();
    let sw_click = shared_workspace_id.to_owned();
    let tid_click = node.remote.thread_id.clone();

    let state_ctx = Rc::clone(state);
    let store_ctx = Rc::clone(&cx.store);
    let ref_ctx = reference.clone();
    let has_parent = node
        .remote
        .parent_thread_id
        .as_deref()
        .is_some_and(|p| !p.trim().is_empty());

    let chevron_el: AnyElement = if node.child_count > 0 {
        let state_col = Rc::clone(state);
        let collapse_key = remote_parent_collapse_key(host_id, &node.remote.thread_id);
        let is_col = node.collapsed;
        with_neutral_focus(
            view()
                .w(px(20.))
                .h(px(24.))
                .rounded(theme.r_chip)
                .cursor_pointer()
                .hover(move |s| s.bg(hover_bg))
                .on_press(move || {
                    state_col.toggle_parent_collapsed(&collapse_key);
                })
                .flex()
                .items_center()
                .justify_center()
                .child(
                    text(if is_col { "▸" } else { "▾" })
                        .text_size(ui_font)
                        .text_color(theme.text_faint),
                ),
            theme,
        )
        .into_element()
    } else {
        view().w(px(20.)).h(px(24.)).flex_shrink_0().into_element()
    };

    let depth_badge = geom.as_ref().and_then(|g| g.depth_badge.clone());
    let chip = if node.collapsed || node.child_count > 0 {
        render_descendant_summary_chip(
            theme,
            node.descendant_count.max(node.child_count),
            node.pending_descendant_count,
            node.running_descendant_count,
            node.failed_descendant_count,
            node.unread_descendant_count,
            offline,
        )
    } else {
        None
    };
    let trailing_status = render_row_status_badge(state, theme, status, offline);

    with_neutral_focus(
        view()
            .test_id(&format!(
                "sidebar-thread-remote-{}-{}",
                host_id, node.remote.thread_id
            ))
            .w_full()
            .min_h(px(32.))
            .pl(px(left_pad))
            .pr(px(8.))
            .py(px(3.))
            .rounded(r_control)
            .bg(if is_selected {
                theme.active
            } else {
                Hsla::transparent_black()
            })
            .cursor_pointer()
            .hover(move |s| s.bg(hover_bg))
            .drag_value(thread_drag_value(reference))
            .drag_preview(preview)
            .on_press(move || {
                cx_click.dispatch(remote_select_thread_intent(
                    hid_click.clone(),
                    sw_click.clone(),
                    tid_click.clone(),
                ));
                if in_narrow_drawer {
                    cx_click.dispatch(UiIntent::DismissOverlay(
                        OverlayDismissTarget::NarrowSidebarDrawer,
                    ));
                }
            })
            .on_context_menu(move |ev: &ContextMenuEvent| {
                state_ctx.open_thread_menu(
                    &store_ctx,
                    ThreadContextMenuState {
                        reference: ref_ctx.clone(),
                        has_parent_thread: has_parent,
                        unread_descendant_keys: unread_descendant_keys.clone(),
                        x: ev.page_position.x.0,
                        y: ev.page_position.y.0,
                    },
                );
            })
            .flex()
            .flex_row()
            .items_center()
            .gap(px(5.))
            .child(chevron_el)
            .child(
                text(SharedString::from(icon.glyph()))
                    .text_size(ui_font)
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(if offline {
                        theme.text_ghost
                    } else {
                        icon.color(theme.mode)
                    }),
            )
            .when_some(depth_badge, |el, badge| {
                el.child(
                    text(SharedString::from(badge))
                        .text_size(ui_font)
                        .text_color(theme.text_faint)
                        .whitespace_nowrap(),
                )
            })
            .child(
                view().flex_1().min_w(px(0.)).overflow_hidden().child(
                    text(SharedString::from(title_clean))
                        .text_size(ui_font)
                        .font_weight(if is_selected || attention {
                            FontWeight::SEMIBOLD
                        } else {
                            FontWeight::NORMAL
                        })
                        .text_color(if offline {
                            theme.text_faint
                        } else if is_selected || attention {
                            theme.text
                        } else {
                            theme.text_muted
                        })
                        .truncate(),
                ),
            )
            .when_some(chip, |el, c| el.child(c))
            .when_some(trailing_status, |el, st| el.child(st)),
        theme,
    )
    .into_element()
}

/// Renders the pinned sessions section (`置顶`).
#[allow(clippy::too_many_arguments)]
pub fn render_pinned_section(
    cx: &FeatureCtx,
    state: &Rc<SidebarState>,
    theme: &NshTheme,
    store: &WorkbenchStore,
    pinned_entries: &[SidebarPinnedEntry<'_>],
    unread_threads: &BTreeMap<String, TurnOutcome>,
    descendant_counts: &BTreeMap<String, usize>,
    in_narrow_drawer: bool,
) -> Option<AnyElement> {
    if pinned_entries.is_empty() {
        return None;
    }
    let ui_font = px(theme.typo.ui_sm_size.max(15.));
    let mut section = view()
        .test_id("sidebar-pinned-section")
        .w_full()
        .px(px(6.))
        .py(px(6.))
        .border_b_1()
        .border_color(theme.line)
        .flex()
        .flex_col()
        .gap(px(2.))
        .child(
            view().px(px(6.)).pb(px(2.)).child(
                text(SharedString::from(format!(
                    "置顶 · {}",
                    pinned_entries.len()
                )))
                .text_size(ui_font)
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(theme.text_faint),
            ),
        );

    for entry in pinned_entries {
        match entry {
            SidebarPinnedEntry::Local(local) => {
                let rows = render_local_family_rows(
                    cx,
                    state,
                    theme,
                    store,
                    &local.family,
                    unread_threads,
                    descendant_counts,
                    in_narrow_drawer,
                );
                for row in rows {
                    section = section.child(row);
                }
            }
            SidebarPinnedEntry::Remote(remote) => {
                let offline = remote.peer_status != PeerConnectionStatus::Online;
                let rows = render_remote_family_rows(
                    cx,
                    state,
                    theme,
                    remote.host_id,
                    &remote.host_display_name,
                    remote.shared_workspace_id,
                    &remote.family,
                    unread_threads,
                    offline,
                    in_narrow_drawer,
                );
                for row in rows {
                    section = section.child(row);
                }
            }
            SidebarPinnedEntry::RemotePending(pending) => {
                let reference = ThreadReference::remote(
                    pending.host_id.clone(),
                    pending.thread_id.clone(),
                    pending.thread_title.clone(),
                    pending.harness,
                );
                let host_tag = format_short_host_tag(&pending.host_display_name);
                let preview = render_thread_drag_preview(theme, &reference, Some(&host_tag));
                let cx_sel = cx.clone();
                let hid = pending.host_id.clone();
                let sw_id = pending.shared_workspace_id.clone();
                let tid = pending.thread_id.clone();
                let hover_bg = theme.hover;
                let title = strip_sidebar_markdown_bold(&pending.thread_title);
                let sig_pending = theme.signal(SignalPriority::Pending);

                section = section.child(with_neutral_focus(
                    view()
                        .w_full()
                        .h(px(32.))
                        .px(px(8.))
                        .rounded(theme.r_control)
                        .cursor_pointer()
                        .hover(move |s| s.bg(hover_bg))
                        .drag_value(thread_drag_value(reference))
                        .drag_preview(preview)
                        .on_press(move || {
                            cx_sel.dispatch(remote_select_thread_intent(
                                hid.clone(),
                                sw_id.clone(),
                                tid.clone(),
                            ));
                            if in_narrow_drawer {
                                cx_sel.dispatch(UiIntent::DismissOverlay(
                                    OverlayDismissTarget::NarrowSidebarDrawer,
                                ));
                            }
                        })
                        .flex()
                        .flex_row()
                        .items_center()
                        .justify_between()
                        .gap(px(6.))
                        .child(
                            text(SharedString::from(title))
                                .text_size(ui_font)
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(theme.text)
                                .truncate(),
                        )
                        .child(
                            text(SharedString::from(format!("!{}", pending.pending_count)))
                                .text_size(ui_font)
                                .text_color(sig_pending.ink),
                        ),
                    theme,
                ));
            }
        }
    }

    Some(section.into_element())
}

/// Renders one local workspace section with collapse/expand, right-click menu, `+` new-thread
/// action, and per-workspace root lazy-load pagination (`WORKSPACE_DEFAULT_VISIBLE_ROOTS = 5`).
#[allow(clippy::too_many_arguments)]
pub fn render_local_workspace_section(
    cx: &FeatureCtx,
    state: &Rc<SidebarState>,
    theme: &NshTheme,
    store: &WorkbenchStore,
    section: &SidebarLocalWorkspaceSection<'_>,
    unread_threads: &BTreeMap<String, TurnOutcome>,
    descendant_counts: &BTreeMap<String, usize>,
    in_narrow_drawer: bool,
) -> AnyElement {
    let ui_font = px(theme.typo.ui_sm_size.max(15.));
    let hover_bg = theme.hover;
    let r_control = theme.r_control;
    let ws = section.workspace;
    let ws_collapsed = state.collapsed_workspaces.get().contains(&ws.id);
    let expanded_all = state.expanded_workspace_roots.get().contains(&ws.id);
    let bypass_truncation = !state.search_query.get().trim().is_empty() || state.inbox_only.get();

    let protected_flags: Vec<bool> = section
        .families
        .iter()
        .map(|entry| is_local_family_protected(entry, store))
        .collect();
    let slice =
        select_visible_workspace_roots(&protected_flags, 0, expanded_all, bypass_truncation);

    let ws_id_col = ws.id.clone();
    let state_col = Rc::clone(state);

    let state_ctx = Rc::clone(state);
    let store_ctx = Rc::clone(&cx.store);
    let ws_id_ctx = ws.id.clone();
    let ws_name_ctx = ws.name.clone();
    let ws_path_ctx = ws.path.clone();

    let cx_new = cx.clone();
    let ws_id_new = ws.id.clone();

    let ws_icon = if is_uncategorized_workspace_id(&ws.id) {
        "📥"
    } else if ws_collapsed {
        "▸"
    } else {
        "▾"
    };

    let header = view()
        .test_id(&format!("sidebar-workspace-header-{}", ws.id))
        .w_full()
        .h(px(32.))
        .px(px(6.))
        .flex()
        .flex_row()
        .items_center()
        .justify_between()
        .gap(px(4.))
        .child(with_neutral_focus(
            view()
                .flex_1()
                .min_w(px(0.))
                .h(px(28.))
                .px(px(6.))
                .rounded(r_control)
                .cursor_pointer()
                .hover(move |s| s.bg(hover_bg))
                .on_press(move || {
                    state_col.toggle_workspace_collapsed(&ws_id_col);
                })
                .on_context_menu(move |ev: &ContextMenuEvent| {
                    state_ctx.open_workspace_menu(
                        &store_ctx,
                        WorkspaceContextMenuState {
                            workspace_id: ws_id_ctx.clone(),
                            workspace_name: ws_name_ctx.clone(),
                            workspace_path: ws_path_ctx.clone(),
                            x: ev.page_position.x.0,
                            y: ev.page_position.y.0,
                        },
                    );
                })
                .flex()
                .flex_row()
                .items_center()
                .gap(px(6.))
                .child(
                    text(SharedString::from(ws_icon))
                        .text_size(ui_font)
                        .text_color(theme.text_faint),
                )
                .child(
                    view().flex_1().min_w(px(0.)).overflow_hidden().child(
                        text(SharedString::from(ws.name.clone()))
                            .text_size(ui_font)
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(theme.text)
                            .truncate(),
                    ),
                )
                .child(
                    text(SharedString::from(format!(
                        "{}",
                        section.total_thread_count
                    )))
                    .text_size(ui_font)
                    .text_color(theme.text_faint)
                    .whitespace_nowrap(),
                ),
            theme,
        ))
        .child(with_neutral_focus(
            view()
                .test_id(&format!("sidebar-workspace-new-thread-{}", ws.id))
                .w(px(28.))
                .h(px(28.))
                .rounded(r_control)
                .cursor_pointer()
                .hover(move |s| s.bg(hover_bg))
                .on_press(move || {
                    cx_new.dispatch(UiIntent::NewThread {
                        workspace_id: Some(ws_id_new.clone()),
                        harness: None,
                        host_id: None,
                        shared_workspace_id: None,
                    });
                    if in_narrow_drawer {
                        cx_new.dispatch(UiIntent::DismissOverlay(
                            OverlayDismissTarget::NarrowSidebarDrawer,
                        ));
                    }
                })
                .flex()
                .items_center()
                .justify_center()
                .child(
                    text("+")
                        .text_size(ui_font)
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(theme.text_muted),
                ),
            theme,
        ));

    let mut group_el = view()
        .test_id(&format!("sidebar-workspace-group-{}", ws.id))
        .w_full()
        .px(px(4.))
        .py(px(2.))
        .flex()
        .flex_col()
        .gap(px(2.))
        .child(header);

    if !ws_collapsed {
        if section.families.is_empty() {
            group_el = group_el.child(
                view().pl(px(28.)).py(px(4.)).child(
                    text("暂无会话")
                        .text_size(ui_font)
                        .text_color(theme.text_faint),
                ),
            );
        } else {
            for idx in slice.visible_indices {
                let entry = &section.families[idx];
                let rows = render_local_family_rows(
                    cx,
                    state,
                    theme,
                    store,
                    &entry.family,
                    unread_threads,
                    descendant_counts,
                    in_narrow_drawer,
                );
                for row in rows {
                    group_el = group_el.child(row);
                }
            }

            if slice.hidden_count > 0 || slice.can_collapse {
                let state_more = Rc::clone(state);
                let ws_id_more = ws.id.clone();
                let label = if slice.hidden_count > 0 {
                    format!("展开更多 ({})", slice.hidden_count)
                } else {
                    "收起更多".to_owned()
                };
                group_el = group_el.child(with_neutral_focus(
                    view()
                        .test_id(&format!("sidebar-workspace-more-{}", ws.id))
                        .w_full()
                        .h(px(28.))
                        .pl(px(26.))
                        .pr(px(8.))
                        .rounded(r_control)
                        .cursor_pointer()
                        .hover(move |s| s.bg(hover_bg))
                        .on_press(move || {
                            state_more.toggle_workspace_roots_expanded(&ws_id_more);
                        })
                        .flex()
                        .items_center()
                        .child(
                            text(SharedString::from(label))
                                .text_size(ui_font)
                                .text_color(theme.text_faint),
                        ),
                    theme,
                ));
            }
        }
    }

    group_el.into_element()
}
