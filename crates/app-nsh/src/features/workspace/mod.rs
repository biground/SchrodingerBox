//! Stage 2 Domain — Right 440 DIP Workspace / Inspector Panel (`WO-211`).
//!
//! Exclusive writable subtree for WO-211: `crates/app-nsh/src/features/workspace/**`.
//! Owns:
//! - Permanent 4-tab right inspector shell (`审阅` · `文件` · `会话` │ `草稿纸`)
//! - Cross-session Pending Approvals/Questions with exact [`CardTargetContext`] delegation &
//!   read-only Compare View (`review_pending.rs`)
//! - Session Confirmed Changes + Worktree Git Diff with line-level [`DiffAnchor`] annotations &
//!   large-diff folding (`review_diff.rs`)
//! - Independent `PREFLIGHT_SLOT_DIFF_ANNOTATIONS` preflight reviewer (`diff_preflight.rs`),
//!   fully operational even when the right inspector panel is closed
//! - Session Asset Library with 2-column thumbnails, HTML snapshots, and isolated
//!   `PageConsumer::LibraryInspector` pagination (`files_library.rs`)
//! - Local lazy single-level workspace directory tree & `(host_id, shared_workspace_id)`-isolated
//!   remote read-only file browser (`files_tree.rs`)
//! - Session Context & Token breakdown (`session_context.rs`) and Background tasks
//!   (`session_background.rs`)
//! - Clean delegation of `Session(Btw)` & `Scratchpad` to `AuxSlotPort` (`212`).

pub mod diff_preflight;
pub mod files_library;
pub mod files_tree;
pub mod review_diff;
pub mod review_pending;
pub mod session_background;
pub mod session_context;
pub mod shell;

#[cfg(test)]
mod tests;

use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::rc::Rc;

use nsh_core::prelude::*;
use workbench_core::command::{CoreEvent, UiCommand};
use workbench_core::layout::RightPanelTab;
use workbench_core::model::files::list_workspace_dir_for_tree;
use workbench_core::model::{
    DEFAULT_MAX_FILE_PREVIEW_BYTES, FilePreviewDocument, TranscriptPage, WorkspaceDirListing,
    is_ignored_workspace_dir, read_artifact_markdown_preview, read_workspace_file_preview,
};

use crate::contracts::{
    DraftMutation, FeatureCtx, FilesSubTab, PREFLIGHT_SLOT_DIFF_ANNOTATIONS, PaletteCommandSpec,
    PreflightReviewPort, ReviewSubTab, RightPanelRoute, SessionSubTab, UiIntent,
};
use crate::platform_open::file_cache_fingerprint;
use crate::shell::shortcuts::ShellFocusRegion;
use crate::store::UiStore;
use crate::theme::{TOAST_DEFAULT_DURATION, ToastTone};

use self::diff_preflight::{
    DiffAnchor, DiffAnchorCheckResult, DiffAnchorVerifier, DiffPreflightCoordinator,
    DiffPreflightReviewer, GitRow, GitSnapshot, git_snapshot,
};
use self::files_library::{
    HtmlDetailState, LibraryFilter, load_or_capture_html_snapshot_blocking,
    read_html_skeleton_bounded, validate_html_preview_path,
};
use self::files_tree::{
    RemoteFileBrowserState, dispatch_load_remote_dir, dispatch_read_remote_file,
    is_permission_denied_message,
};
use self::review_diff::DiffSectionMode;
use self::review_pending::{PendingCompareState, PendingRequest, PendingTarget};

/// Unified workspace Toast publisher (`P1-1`): records the toast item, clears any stale action
/// binding, schedules auto-expiry via `UiStore::schedule_toast_expiry`, and bumps `toast_rev`
/// so the floating Toast overlay always renders and auto-dismisses cleanly.
pub fn show_workspace_toast(ui: &UiStore, tone: ToastTone, message: impl Into<String>) -> u64 {
    let id = ui.toast.borrow_mut().show(tone, message);
    ui.signals.toast_action.set(None);
    ui.schedule_toast_expiry(id, TOAST_DEFAULT_DURATION);
    let next = ui.signals.toast_rev.get_untracked().saturating_add(1);
    ui.signals.toast_rev.set(next);
    id
}

fn is_archived_view_active(model: &workbench_core::model::WorkbenchStore) -> bool {
    model.is_viewing_archived_thread() || model.viewing_archived_thread.is_some()
}

/// Parses a `CoreEvent::Error` operation formatted as `"<prefix><first>/<second>)"` into
/// `(first, second)` (`P1-4`, `P2-3`). Returns `None` when malformed or missing either side.
pub fn parse_remote_op_pair(operation: &str, prefix: &str) -> Option<(String, String)> {
    let rest = operation.strip_prefix(prefix)?.strip_suffix(')')?;
    let (first, second) = rest.split_once('/')?;
    let first = first.trim();
    let second = second.trim();
    (!first.is_empty() && !second.is_empty()).then(|| (first.to_owned(), second.to_owned()))
}

thread_local! {
    /// Per-`UiStore` controller registry keyed by `Rc::as_ptr(&store) as usize` so `install(cx)`
    /// and `mount(cx)` share the exact same controller instance, automatically evicted when
    /// `store.app_owner` disposes (`P2-14`).
    static CONTROLLERS: RefCell<BTreeMap<usize, Rc<WorkspaceController>>> =
        const { RefCell::new(BTreeMap::new()) };
}

fn store_key(store: &UiStore) -> usize {
    store as *const UiStore as usize
}

pub(crate) fn controller_for_store(store: &Rc<UiStore>) -> Rc<WorkspaceController> {
    let key = store_key(store);
    if let Some(existing) = CONTROLLERS.with(|reg| reg.borrow().get(&key).cloned()) {
        return existing;
    }
    let ctl = Rc::new(WorkspaceController::new());
    {
        let ctl_pf = Rc::clone(&ctl);
        ctl.preflight.set_on_state_updated(move || {
            ctl_pf.bump_local();
        });
    }
    CONTROLLERS.with(|reg| {
        reg.borrow_mut().insert(key, Rc::clone(&ctl));
    });
    // Evict registry entry automatically when the owning `UiStore::app_owner` is disposed (`P2-14`).
    store.app_owner.run(|| {
        cleanup(move || {
            CONTROLLERS.with(|reg| {
                reg.borrow_mut().remove(&key);
            });
        });
    });
    ctl
}

/// Shared per-workbench controller backing WO-211 UI, observers, intent handlers, F6 focus, and
/// the independent `PREFLIGHT_SLOT_DIFF_ANNOTATIONS` coordinator.
pub struct WorkspaceController {
    /// Fine-grained workspace-local revision signal (only triggers workspace sub-views).
    pub local_rev: Signal<u64>,
    pub diff_section_mode: Signal<DiffSectionMode>,
    pub library_filter: Signal<LibraryFilter>,
    pub library_query: Signal<String>,
    pub show_ignored_files: Signal<bool>,

    /// Last remembered sub-tab per permanent top-level tab.
    pub last_review_sub: RefCell<ReviewSubTab>,
    pub last_files_sub: RefCell<FilesSubTab>,
    pub last_session_sub: RefCell<SessionSubTab>,

    /// Real F6 focus target when right panel is mounted; cleared on `cleanup`.
    pub mounted_panel_count: Cell<usize>,
    pub mounted_focus_ref: RefCell<Option<ElementRef>>,

    /// Independent Diff annotation preflight reviewer coordinator (works even when panel closed).
    pub preflight: Rc<DiffPreflightCoordinator>,

    /// Pending approval/question selection, Compare View, per-target rejection drafts (`P1-7`),
    /// and in-flight anti-double-submit guard (`P2-9`).
    pub pending_compare: RefCell<PendingCompareState>,
    pub pending_expanded_reason: RefCell<Option<PendingTarget>>,
    pub pending_reason_drafts: RefCell<BTreeMap<PendingTarget, String>>,
    pub pending_submitting: RefCell<Option<PendingTarget>>,

    /// Confirmed diff collapse/full-expand keys, focus path, read-mark tracking & Worktree Git
    /// state strictly isolated per `(thread_id, dir)` with monotonic request generation (`P1-5`).
    pub collapsed_diff_keys: RefCell<BTreeSet<String>>,
    pub focus_change_path: RefCell<Option<String>>,
    pub marked_changes_read_threads: RefCell<BTreeSet<String>>,
    pub remote_changes_denied: RefCell<Option<(String, String)>>,
    pub requested_remote_changes_key: RefCell<Option<(String, String)>>,
    pub git_snapshot_scope: RefCell<Option<(String, String)>>,
    pub git_refreshing_scope: RefCell<Option<(String, String)>>,
    pub git_request_gen: Cell<u64>,
    pub git_snapshot: RefCell<Option<Result<GitSnapshot, String>>>,
    pub selected_git_row: RefCell<Option<GitRow>>,
    /// Per-thread inline Diff annotation editor state (`P1-6`: never leaks across threads).
    pub diff_editors: RefCell<BTreeMap<String, (DiffAnchor, String)>>,
    next_diff_ann_seq: RefCell<u64>,

    /// Isolated `PageConsumer::LibraryInspector` history pages (never touches main transcript),
    /// single-flight pagination guard (`P2-14`), and async HTML detail state (`P1-8`).
    pub inspector_pages: RefCell<Vec<TranscriptPage>>,
    pub library_history_loading: RefCell<Option<(String, i64)>>,
    pub html_detail_state: RefCell<Option<HtmlDetailState>>,
    pub html_detail_thread_scope: RefCell<Option<String>>,
    pub html_detail_gen: Cell<u64>,
    /// Successful PNG snapshot cache keyed strictly by `(canonical_path, mtime_secs, mtime_nanos, len)`.
    pub html_snapshot_cache: RefCell<BTreeMap<(PathBuf, u64, u32, u64), PathBuf>>,

    /// Local lazy directory tree & read-only preview state.
    pub local_workspace_root: RefCell<Option<String>>,
    pub loaded_dirs: RefCell<BTreeMap<String, WorkspaceDirListing>>,
    pub expanded_dirs: RefCell<BTreeSet<String>>,
    pub loading_dirs: RefCell<BTreeSet<String>>,
    pub local_tree_error: RefCell<Option<String>>,
    pub selected_tree_path: RefCell<Option<String>>,
    pub local_preview: RefCell<Option<FilePreviewDocument>>,
    pub local_preview_error: RefCell<Option<String>>,

    /// Strictly `(host_id, shared_workspace_id)`-isolated remote file browser state.
    pub remote_files: RefCell<RemoteFileBrowserState>,

    /// View-only hidden historical context items per session scope.
    pub dismissed_context_keys: RefCell<BTreeMap<String, BTreeSet<String>>>,

    /// Transient copied badge key.
    pub copied_key: RefCell<Option<String>>,
}

impl Default for WorkspaceController {
    fn default() -> Self {
        Self::new()
    }
}

impl WorkspaceController {
    pub fn new() -> Self {
        Self {
            local_rev: signal(0),
            diff_section_mode: signal(DiffSectionMode::ConfirmedChanges),
            library_filter: signal(LibraryFilter::All),
            library_query: signal(String::new()),
            show_ignored_files: signal(false),
            last_review_sub: RefCell::new(ReviewSubTab::Pending),
            last_files_sub: RefCell::new(FilesSubTab::Library),
            last_session_sub: RefCell::new(SessionSubTab::Context),
            mounted_panel_count: Cell::new(0),
            mounted_focus_ref: RefCell::new(None),
            preflight: Rc::new(DiffPreflightCoordinator::default()),
            pending_compare: RefCell::new(PendingCompareState::default()),
            pending_expanded_reason: RefCell::new(None),
            pending_reason_drafts: RefCell::new(BTreeMap::new()),
            pending_submitting: RefCell::new(None),
            collapsed_diff_keys: RefCell::new(BTreeSet::new()),
            focus_change_path: RefCell::new(None),
            marked_changes_read_threads: RefCell::new(BTreeSet::new()),
            remote_changes_denied: RefCell::new(None),
            requested_remote_changes_key: RefCell::new(None),
            git_snapshot_scope: RefCell::new(None),
            git_refreshing_scope: RefCell::new(None),
            git_request_gen: Cell::new(0),
            git_snapshot: RefCell::new(None),
            selected_git_row: RefCell::new(None),
            diff_editors: RefCell::new(BTreeMap::new()),
            next_diff_ann_seq: RefCell::new(1),
            inspector_pages: RefCell::new(Vec::new()),
            library_history_loading: RefCell::new(None),
            html_detail_state: RefCell::new(None),
            html_detail_thread_scope: RefCell::new(None),
            html_detail_gen: Cell::new(0),
            html_snapshot_cache: RefCell::new(BTreeMap::new()),
            local_workspace_root: RefCell::new(None),
            loaded_dirs: RefCell::new(BTreeMap::new()),
            expanded_dirs: RefCell::new(BTreeSet::new()),
            loading_dirs: RefCell::new(BTreeSet::new()),
            local_tree_error: RefCell::new(None),
            selected_tree_path: RefCell::new(None),
            local_preview: RefCell::new(None),
            local_preview_error: RefCell::new(None),
            remote_files: RefCell::new(RemoteFileBrowserState::default()),
            dismissed_context_keys: RefCell::new(BTreeMap::new()),
            copied_key: RefCell::new(None),
        }
    }

    pub fn bump_local(&self) {
        let next = self.local_rev.get_untracked().saturating_add(1);
        self.local_rev.set(next);
    }

    pub fn remember_review_sub(&self, sub: ReviewSubTab) {
        *self.last_review_sub.borrow_mut() = sub;
    }

    pub fn remember_files_sub(&self, sub: FilesSubTab) {
        *self.last_files_sub.borrow_mut() = sub;
    }

    pub fn remember_session_sub(&self, sub: SessionSubTab) {
        *self.last_session_sub.borrow_mut() = sub;
    }

    pub fn sync_remembered_subtab_from_route(&self, route: RightPanelRoute) {
        match route {
            RightPanelRoute::Review(sub) => self.remember_review_sub(sub),
            RightPanelRoute::Files(sub) => self.remember_files_sub(sub),
            RightPanelRoute::Session(sub) => self.remember_session_sub(sub),
            RightPanelRoute::Scratchpad => {}
        }
    }

    pub fn route_for_tab(&self, tab: RightPanelTab) -> RightPanelRoute {
        RightPanelRoute::from_tab(
            tab,
            *self.last_review_sub.borrow(),
            *self.last_files_sub.borrow(),
            *self.last_session_sub.borrow(),
        )
    }

    /// Reconciles active-thread-scoped caches whenever `active_thread` or workspace changes (`P1-5`).
    pub fn sync_on_active_thread_change(&self, cx: &FeatureCtx) {
        let mut changed = self.sync_git_scope(&cx.store);
        let active_tid = cx
            .store
            .model
            .borrow()
            .active_display_thread()
            .map(|t| t.id.clone());

        let stale_html_detail = self.html_detail_state.borrow().is_some()
            && *self.html_detail_thread_scope.borrow() != active_tid;
        if stale_html_detail {
            self.html_detail_gen
                .set(self.html_detail_gen.get().saturating_add(1));
            *self.html_detail_state.borrow_mut() = None;
            *self.html_detail_thread_scope.borrow_mut() = None;
            changed = true;
        }

        let loading_tid = self
            .library_history_loading
            .borrow()
            .as_ref()
            .map(|(tid, _)| tid.clone());
        if let Some(loading_tid) = loading_tid
            && active_tid.as_deref() != Some(loading_tid.as_str())
        {
            *self.library_history_loading.borrow_mut() = None;
            changed = true;
        }

        if changed {
            self.bump_local();
        }
    }

    // ---- F6 Focus Consumer Management ----

    pub fn attach_panel_mount(&self, rf: Option<ElementRef>) {
        self.mounted_panel_count
            .set(self.mounted_panel_count.get().saturating_add(1));
        if rf.is_some() {
            *self.mounted_focus_ref.borrow_mut() = rf;
        }
    }

    pub fn detach_panel_mount(&self, rf: Option<ElementRef>) {
        let next = self.mounted_panel_count.get().saturating_sub(1);
        self.mounted_panel_count.set(next);
        let mut slot = self.mounted_focus_ref.borrow_mut();
        if next == 0
            || (rf.is_some()
                && slot.is_some_and(|current| rf.is_some_and(|r| current.node() == r.node())))
        {
            *slot = None;
        }
    }

    /// Attempts to focus the mounted right-panel landmark. Returns `false` when closed/unmounted.
    pub fn focus_right_panel(&self, ui: &UiStore) -> bool {
        if !ui.signals.right_panel_open.get_untracked() || self.mounted_panel_count.get() == 0 {
            return false;
        }
        if nsh_core::element::try_os().is_some() {
            let Some(rf) = *self.mounted_focus_ref.borrow() else {
                return false;
            };
            if rf.node().is_none() {
                return false;
            }
            rf.focus();
        }
        true
    }

    // ---- Pending Approvals & Compare View ----

    pub fn select_pending_request(&self, req: PendingRequest) {
        self.pending_compare.borrow_mut().select_primary(req);
        *self.pending_expanded_reason.borrow_mut() = None;
        self.bump_local();
    }

    pub fn clear_selected_pending(&self) {
        self.pending_compare.borrow_mut().primary = None;
        *self.pending_expanded_reason.borrow_mut() = None;
        self.bump_local();
    }

    pub fn pin_compare_request(&self, req: PendingRequest) {
        self.pending_compare.borrow_mut().pin_compare(req);
        self.bump_local();
    }

    pub fn swap_pending_compare(&self) -> bool {
        let swapped = self.pending_compare.borrow_mut().swap();
        if swapped {
            self.bump_local();
        }
        swapped
    }

    pub fn clear_compare_request(&self) {
        self.pending_compare.borrow_mut().clear_compare();
        self.bump_local();
    }

    pub fn toggle_pending_reason(&self, key: PendingTarget) {
        let mut slot = self.pending_expanded_reason.borrow_mut();
        if slot.as_ref() == Some(&key) {
            *slot = None;
        } else {
            *slot = Some(key);
        }
        self.bump_local();
    }

    pub fn pending_reason_draft_for(&self, key: &PendingTarget) -> String {
        self.pending_reason_drafts
            .borrow()
            .get(key)
            .cloned()
            .unwrap_or_default()
    }

    pub fn set_pending_reason_draft_for(&self, key: PendingTarget, text: String) {
        if text.is_empty() {
            self.pending_reason_drafts.borrow_mut().remove(&key);
        } else {
            self.pending_reason_drafts.borrow_mut().insert(key, text);
        }
    }

    pub fn take_pending_reason_note_for(&self, key: &PendingTarget) -> Option<String> {
        let raw = self
            .pending_reason_drafts
            .borrow_mut()
            .remove(key)
            .unwrap_or_default();
        let trimmed = raw.trim();
        (!trimmed.is_empty()).then(|| trimmed.to_owned())
    }

    pub fn begin_pending_submit(&self, key: PendingTarget) -> bool {
        let mut slot = self.pending_submitting.borrow_mut();
        if slot.is_some() {
            return false;
        }
        *slot = Some(key);
        drop(slot);
        self.bump_local();
        true
    }

    pub fn finish_local_pending_submit(&self, key: &PendingTarget) {
        if !key.remote {
            let mut slot = self.pending_submitting.borrow_mut();
            if slot.as_ref() == Some(key) {
                *slot = None;
            }
        }
    }

    // ---- Confirmed Diff, Remote Changes & Worktree Git ----

    pub fn mark_changes_read_if_unseen(&self, thread_id: &str) -> bool {
        self.marked_changes_read_threads
            .borrow_mut()
            .insert(thread_id.to_owned())
    }

    /// Executes the foreground `MarkChangesRead` gate outside render closures (`P2-5`, `P2-10`):
    /// clears `has_unread_changes` in memory immediately and persists `UiCommand::MarkChangesRead`.
    pub fn maybe_mark_changes_read(&self, cx: &FeatureCtx) -> bool {
        if !cx.store.signals.right_panel_open.get_untracked()
            || cx.store.signals.right_panel_route.get_untracked()
                != RightPanelRoute::Review(ReviewSubTab::Diff)
            || self.diff_section_mode.get_untracked() != DiffSectionMode::ConfirmedChanges
            || !cx.store.signals.workbench_window_active.get_untracked()
            || crate::shell::esc_stack::has_blocking_modal_overlay(
                cx.store.overlays.borrow().to_blocking_modal_state(),
            )
        {
            return false;
        }
        let tid = {
            let mut model = cx.store.model.borrow_mut();
            if model.is_remote_composer_target() || is_archived_view_active(&model) {
                return false;
            }
            let Some(tid) = model.active_thread_id.clone() else {
                return false;
            };
            let unread = model
                .active_display_thread()
                .is_some_and(|t| t.id == tid && t.has_unread_changes);
            if !unread || !self.mark_changes_read_if_unseen(&tid) {
                return false;
            }
            let _ = model.mark_thread_changes_read(&tid);
            tid
        };
        let next_ws = cx
            .store
            .signals
            .workspace_rev
            .get_untracked()
            .saturating_add(1);
        cx.store.signals.workspace_rev.set(next_ws);
        let next_sb = cx
            .store
            .signals
            .sidebar_rev
            .get_untracked()
            .saturating_add(1);
        cx.store.signals.sidebar_rev.set(next_sb);
        self.bump_local();
        cx.dispatch(UiIntent::DispatchCore(Box::new(
            UiCommand::MarkChangesRead { thread_id: tid },
        )));
        true
    }

    pub fn clear_remote_changes_visit_key(&self) {
        *self.requested_remote_changes_key.borrow_mut() = None;
    }

    /// Loads confirmed remote thread changes via `UiCommand::LoadRemoteThreadChanges` when the
    /// active remote thread has `allow_read_diff`, or records explicit denial otherwise (`P1-4`).
    pub fn request_remote_thread_changes_if_eligible(&self, cx: &FeatureCtx) -> bool {
        let target = {
            let model = cx.store.model.borrow();
            model.active_remote_thread().map(|r| {
                (
                    r.host_id.clone(),
                    r.shared_workspace_id.clone(),
                    r.summary.thread_id.clone(),
                )
            })
        };
        let Some((host_id, shared_workspace_id, thread_id)) = target else {
            return false;
        };
        self.request_remote_thread_changes_for(cx, &host_id, &shared_workspace_id, &thread_id)
    }

    pub fn request_remote_thread_changes_for(
        &self,
        cx: &FeatureCtx,
        host_id: &str,
        shared_workspace_id: &str,
        thread_id: &str,
    ) -> bool {
        let allow_read_diff = {
            let model = cx.store.model.borrow();
            model
                .remote_capabilities_for(host_id, Some(shared_workspace_id))
                .is_none_or(|caps| caps.capabilities.allow_read_diff)
        };
        let pair = (host_id.to_owned(), thread_id.to_owned());
        if !allow_read_diff {
            *self.remote_changes_denied.borrow_mut() = Some(pair);
            self.bump_local();
            return false;
        }
        if self.requested_remote_changes_key.borrow().as_ref() == Some(&pair) {
            return false;
        }
        *self.requested_remote_changes_key.borrow_mut() = Some(pair);
        cx.dispatch(UiIntent::DispatchCore(Box::new(
            UiCommand::LoadRemoteThreadChanges {
                host_id: host_id.to_owned(),
                thread_id: thread_id.to_owned(),
                shared_workspace_id: (!shared_workspace_id.trim().is_empty())
                    .then(|| shared_workspace_id.to_owned()),
            },
        )));
        true
    }

    pub fn toggle_diff_key(&self, key: String) {
        let mut set = self.collapsed_diff_keys.borrow_mut();
        if !set.remove(&key) {
            set.insert(key);
        }
        drop(set);
        self.bump_local();
    }

    pub fn resolve_local_git_dir(&self, ui: &UiStore) -> Option<String> {
        let model = ui.model.borrow();
        if model.is_remote_composer_target() || is_archived_view_active(&model) {
            return None;
        }
        if let Some(tid) = model.active_thread_id.as_deref()
            && let Some(wt) = model.thread_worktree_for(tid)
            && !wt.path.trim().is_empty()
        {
            return Some(wt.path.clone());
        }
        model
            .active_thread_workspace()
            .or_else(|| model.active_workspace())
            .map(|w| w.path.clone())
            .filter(|p| !p.trim().is_empty())
    }

    /// Returns the active local `(thread_id, git_dir)` scope used to isolate Git snapshots (`P1-5`).
    pub fn current_git_scope(&self, ui: &UiStore) -> Option<(String, String)> {
        let dir = self.resolve_local_git_dir(ui)?;
        let tid = {
            let model = ui.model.borrow();
            if model.is_remote_composer_target() || is_archived_view_active(&model) {
                return None;
            }
            model.active_thread_id.clone()?
        };
        Some((tid, dir))
    }

    /// Synchronizes Git snapshot scope against the active thread/workspace, immediately discarding
    /// stale snapshots, bumping `git_request_gen`, and invalidating preflight Git epoch (`P1-5`/`P1-2`).
    pub fn sync_git_scope(&self, ui: &UiStore) -> bool {
        let next_scope = self.current_git_scope(ui);
        if *self.git_snapshot_scope.borrow() == next_scope {
            return false;
        }
        self.git_request_gen
            .set(self.git_request_gen.get().saturating_add(1));
        *self.git_snapshot_scope.borrow_mut() = next_scope;
        *self.git_refreshing_scope.borrow_mut() = None;
        *self.git_snapshot.borrow_mut() = None;
        *self.selected_git_row.borrow_mut() = None;
        self.preflight.bump_git_epoch();
        true
    }

    /// Automatically loads the active local thread's Worktree Git snapshot when viewing
    /// `Review(Diff)` in `WorktreeGit` mode and no snapshot or in-flight request exists for the
    /// current `(thread_id, dir)` scope (`P1-5`).
    pub fn ensure_worktree_git_loaded_if_needed(&self, cx: &FeatureCtx) -> bool {
        if !cx.store.signals.right_panel_open.get_untracked()
            || cx.store.signals.right_panel_route.get_untracked()
                != RightPanelRoute::Review(ReviewSubTab::Diff)
            || self.diff_section_mode.get_untracked() != DiffSectionMode::WorktreeGit
        {
            return false;
        }
        let Some(scope) = self.current_git_scope(&cx.store) else {
            return false;
        };
        let already_loaded = *self.git_snapshot_scope.borrow() == Some(scope.clone())
            && self.git_snapshot.borrow().is_some();
        let already_refreshing = *self.git_refreshing_scope.borrow() == Some(scope);
        if already_loaded || already_refreshing {
            return false;
        }
        self.refresh_git(cx, None);
        true
    }

    pub fn set_diff_section_mode(&self, mode: DiffSectionMode, cx: &FeatureCtx) {
        self.diff_section_mode.set(mode);
        let scope_changed = self.sync_git_scope(&cx.store);
        if mode == DiffSectionMode::WorktreeGit
            && (scope_changed || self.git_snapshot.borrow().is_none())
        {
            self.refresh_git(cx, None);
        } else {
            self.bump_local();
        }
    }

    pub fn refresh_git(&self, cx: &FeatureCtx, selected: Option<GitRow>) {
        let _ = self.sync_git_scope(&cx.store);
        let req_gen = self.git_request_gen.get().saturating_add(1);
        self.git_request_gen.set(req_gen);

        if let Some(ref row) = selected {
            *self.selected_git_row.borrow_mut() = Some(row.clone());
        }
        let effective_row = selected.or_else(|| self.selected_git_row.borrow().clone());
        let Some(scope) = self.current_git_scope(&cx.store) else {
            *self.git_snapshot.borrow_mut() = None;
            *self.git_snapshot_scope.borrow_mut() = None;
            *self.git_refreshing_scope.borrow_mut() = None;
            self.bump_local();
            return;
        };
        let (tid, dir) = scope.clone();
        let active_anns = {
            let model = cx.store.model.borrow();
            model.draft_annotations_for(Some(&tid)).to_vec()
        };
        *self.git_refreshing_scope.borrow_mut() = Some(scope.clone());

        if nsh_core::element::try_os().is_some() {
            let ctl = controller_for_store(&cx.store);
            let cx_bg = cx.clone();
            let row_bg = effective_row.clone();
            let dir_bg = dir.clone();
            let verifier = self.preflight.verifier();
            let tid_bg = tid.clone();
            let _task = spawn(async move {
                let res = blocking(move || {
                    let snap_res = git_snapshot(&dir_bg, row_bg.as_ref());
                    let checks: Vec<(
                        workbench_core::model::DraftAnnotation,
                        DiffAnchor,
                        DiffAnchorCheckResult,
                    )> = active_anns
                        .into_iter()
                        .filter_map(|ann| {
                            let anchor = DiffAnchor::decode(&ann)?;
                            if anchor.thread != tid_bg {
                                return None;
                            }
                            let check = verifier.verify_anchor(&anchor);
                            Some((ann, anchor, check))
                        })
                        .collect();
                    (snap_res, checks)
                })
                .await;
                if ctl.git_request_gen.get() == req_gen {
                    *ctl.git_refreshing_scope.borrow_mut() = None;
                }
                if let Ok((snap_res, checks)) = res {
                    if ctl.git_request_gen.get() != req_gen
                        || ctl.current_git_scope(&cx_bg.store).as_ref() != Some(&scope)
                    {
                        return;
                    }
                    *ctl.git_snapshot_scope.borrow_mut() = Some(scope);
                    *ctl.git_snapshot.borrow_mut() = Some(snap_res);
                    ctl.preflight.bump_git_epoch();
                    ctl.apply_diff_annotation_checks(&cx_bg, &tid, checks);
                    ctl.bump_local();
                }
            });
        } else {
            let snap_res = git_snapshot(&dir, effective_row.as_ref());
            *self.git_refreshing_scope.borrow_mut() = None;
            if self.git_request_gen.get() != req_gen
                || self.current_git_scope(&cx.store).as_ref() != Some(&scope)
            {
                return;
            }
            *self.git_snapshot_scope.borrow_mut() = Some(scope);
            *self.git_snapshot.borrow_mut() = Some(snap_res);
            self.preflight.bump_git_epoch();
            let _ = self.recheck_active_diff_annotations(cx);
            self.bump_local();
        }
    }

    fn apply_diff_annotation_checks(
        &self,
        cx: &FeatureCtx,
        tid: &str,
        checks: Vec<(
            workbench_core::model::DraftAnnotation,
            DiffAnchor,
            DiffAnchorCheckResult,
        )>,
    ) -> usize {
        let mut stale_count = 0usize;
        for (ann, mut anchor, check) in checks {
            match check {
                DiffAnchorCheckResult::Matched => {
                    if !anchor.stale {
                        self.preflight.clear_annotation_state(tid, &ann.id);
                    }
                }
                DiffAnchorCheckResult::Stale { current } => {
                    stale_count += 1;
                    self.preflight.record_observed_stale(tid, &ann.id, current);
                    if !anchor.stale {
                        let mut updated = ann.clone();
                        anchor.mark_stale(&mut updated);
                        cx.dispatch(UiIntent::MutateDraft {
                            target_owner: Some(tid.to_owned()),
                            expected_version: None,
                            mutation: DraftMutation::UpsertAnnotation(updated),
                        });
                    }
                }
                DiffAnchorCheckResult::Blocked { .. } => {}
            }
        }
        stale_count
    }

    /// Re-verifies all Diff annotations on the active local thread using the coordinator's verifier (`P1-3`).
    pub fn recheck_active_diff_annotations(&self, cx: &FeatureCtx) -> usize {
        let verifier = self.preflight.verifier();
        self.recheck_diff_annotations_with(cx, verifier.as_ref())
    }

    /// Re-verifies active local thread Diff annotations with a supplied verifier, latching
    /// `anchor.mark_stale` via `UiIntent::MutateDraft` and populating per-`(thread_id, ann_id)`
    /// rebind candidates (`P1-3`, `P2-4`).
    pub fn recheck_diff_annotations_with(
        &self,
        cx: &FeatureCtx,
        verifier: &dyn DiffAnchorVerifier,
    ) -> usize {
        let (tid, annotations) = {
            let model = cx.store.model.borrow();
            if model.is_remote_composer_target() || is_archived_view_active(&model) {
                return 0;
            }
            let Some(tid) = model.active_thread_id.clone() else {
                return 0;
            };
            let anns = model.draft_annotations_for(Some(&tid)).to_vec();
            (tid, anns)
        };
        let checks: Vec<_> = annotations
            .into_iter()
            .filter_map(|ann| {
                let anchor = DiffAnchor::decode(&ann)?;
                if anchor.thread != tid {
                    return None;
                }
                let check = verifier.verify_anchor(&anchor);
                Some((ann, anchor, check))
            })
            .collect();
        let stale_count = self.apply_diff_annotation_checks(cx, &tid, checks);
        if stale_count > 0 {
            self.bump_local();
        }
        stale_count
    }

    pub fn diff_editor_for_thread(&self, thread_id: &str) -> Option<(DiffAnchor, String)> {
        self.diff_editors.borrow().get(thread_id).cloned()
    }

    pub fn open_diff_editor(&self, anchor: DiffAnchor) {
        let tid = anchor.thread.clone();
        self.diff_editors
            .borrow_mut()
            .insert(tid, (anchor, String::new()));
        self.bump_local();
    }

    pub fn update_diff_editor_note(&self, thread_id: &str, note: String) {
        if let Some((_, existing)) = self.diff_editors.borrow_mut().get_mut(thread_id) {
            *existing = note;
        }
    }

    pub fn cancel_diff_editor(&self, thread_id: &str) {
        if self.diff_editors.borrow_mut().remove(thread_id).is_some() {
            self.bump_local();
        }
    }

    /// Saves the inline Diff annotation strictly for `thread_id`, rejecting cross-thread, remote,
    /// and archived writes (`P1-6`).
    pub fn save_diff_editor(&self, cx: &FeatureCtx, thread_id: &str) -> bool {
        let can_write = {
            let model = cx.store.model.borrow();
            !model.is_remote_composer_target()
                && !is_archived_view_active(&model)
                && model.active_thread_id.as_deref() == Some(thread_id)
                && model
                    .active_display_thread()
                    .is_some_and(|t| t.id == thread_id)
        };
        if !can_write {
            return false;
        }
        let Some((anchor, raw_note)) = self.diff_editors.borrow().get(thread_id).cloned() else {
            return false;
        };
        if anchor.thread != thread_id {
            return false;
        }
        let note = raw_note.trim().to_owned();
        if note.is_empty() {
            return false;
        }
        let ann_id = {
            let model = cx.store.model.borrow();
            let mut seq = self.next_diff_ann_seq.borrow_mut();
            loop {
                let candidate = format!("diff-{}", *seq);
                *seq = seq.saturating_add(1);
                if !model
                    .draft_annotations_for(Some(&anchor.thread))
                    .iter()
                    .any(|a| a.id == candidate)
                {
                    break candidate;
                }
            }
        };
        let ann = anchor.annotation(ann_id, note);
        let thread = anchor.thread.clone();
        self.diff_editors.borrow_mut().remove(thread_id);
        self.preflight.invalidate_draft(&thread);
        cx.dispatch(UiIntent::MutateDraft {
            target_owner: Some(thread),
            expected_version: None,
            mutation: DraftMutation::UpsertAnnotation(ann),
        });
        self.bump_local();
        true
    }

    // ---- Library Inspector Pagination & Async HTML Snapshot ----

    pub fn begin_library_history_load(&self, thread_id: &str, before_seq: i64) -> bool {
        let mut slot = self.library_history_loading.borrow_mut();
        if slot.is_some() {
            return false;
        }
        *slot = Some((thread_id.to_owned(), before_seq));
        drop(slot);
        self.bump_local();
        true
    }

    pub fn clear_library_history_loading(&self) {
        if self.library_history_loading.borrow_mut().take().is_some() {
            self.bump_local();
        }
    }

    pub fn is_library_history_loading(&self) -> bool {
        self.library_history_loading.borrow().is_some()
    }

    pub fn ingest_inspector_page(&self, page: TranscriptPage) {
        *self.library_history_loading.borrow_mut() = None;
        let mut pages = self.inspector_pages.borrow_mut();
        if let Some(existing) = pages
            .iter_mut()
            .find(|p| p.thread_id == page.thread_id && p.earliest_seq == page.earliest_seq)
        {
            *existing = page;
        } else {
            pages.push(page);
            pages.sort_by_key(|p| p.earliest_seq.unwrap_or(i64::MAX));
        }
        drop(pages);
        self.bump_local();
    }

    pub fn inspector_pages_snapshot(&self) -> Vec<TranscriptPage> {
        self.inspector_pages.borrow().clone()
    }

    pub fn earliest_inspector_seq(&self, thread_id: &str) -> Option<i64> {
        self.inspector_pages
            .borrow()
            .iter()
            .filter(|p| p.thread_id == thread_id)
            .filter_map(|p| p.earliest_seq)
            .min()
    }

    /// Validates the target HTML path against workspace / trusted artifact boundaries (`P1-8`/`P2-7`)
    /// and asynchronously loads its bounded skeleton + PNG snapshot off the UI thread.
    pub fn open_html_detail(
        &self,
        cx: &FeatureCtx,
        key: String,
        display_name: String,
        workspace_root: Option<String>,
        display_path: String,
        resolved_path: Option<PathBuf>,
    ) -> bool {
        let canon = match validate_html_preview_path(
            workspace_root.as_deref(),
            &display_path,
            resolved_path.as_deref(),
        ) {
            Ok(p) => p,
            Err(err) => {
                show_workspace_toast(&cx.store, ToastTone::Error, err);
                return false;
            }
        };
        let cached_snap = file_cache_fingerprint(&canon).and_then(|(ms, mn, len)| {
            self.html_snapshot_cache
                .borrow()
                .get(&(canon.clone(), ms, mn, len))
                .cloned()
        });
        let next_gen = self.html_detail_gen.get().saturating_add(1);
        self.html_detail_gen.set(next_gen);
        let active_tid = cx
            .store
            .model
            .borrow()
            .active_display_thread()
            .map(|t| t.id.clone());
        *self.html_detail_thread_scope.borrow_mut() = active_tid;
        *self.html_detail_state.borrow_mut() = Some(HtmlDetailState {
            key,
            display_name: display_name.clone(),
            resolved_path: Some(canon.clone()),
            loading: true,
            skeleton: None,
            snapshot_path: cached_snap.clone(),
            error: None,
            generation: next_gen,
        });
        self.bump_local();
        self.launch_html_detail_load(cx, canon, display_name, next_gen, cached_snap);
        true
    }

    pub fn retry_html_snapshot(&self, cx: &FeatureCtx) {
        let Some(state) = self.html_detail_state.borrow().clone() else {
            return;
        };
        let Some(canon) = state.resolved_path.clone() else {
            return;
        };
        let next_gen = self.html_detail_gen.get().saturating_add(1);
        self.html_detail_gen.set(next_gen);
        *self.html_detail_state.borrow_mut() = Some(HtmlDetailState {
            loading: true,
            error: None,
            generation: next_gen,
            ..state.clone()
        });
        self.bump_local();
        self.launch_html_detail_load(cx, canon, state.display_name, next_gen, None);
    }

    fn launch_html_detail_load(
        &self,
        cx: &FeatureCtx,
        canon: PathBuf,
        display_name: String,
        detail_gen: u64,
        cached_snap: Option<PathBuf>,
    ) {
        if nsh_core::element::try_os().is_some() {
            let ctl = controller_for_store(&cx.store);
            let canon_bg = canon.clone();
            let name_bg = display_name;
            let cached_bg = cached_snap;
            let _task = spawn(async move {
                let res = blocking(move || {
                    let skel = read_html_skeleton_bounded(&canon_bg, &name_bg);
                    let snap_res = match cached_bg {
                        Some(p) => Ok(p),
                        None => load_or_capture_html_snapshot_blocking(&canon_bg),
                    };
                    let fp = file_cache_fingerprint(&canon_bg);
                    (canon_bg, skel, snap_res, fp)
                })
                .await;
                if let Ok((canon_done, skel, snap_res, fp)) = res {
                    if ctl.html_detail_gen.get() != detail_gen {
                        return;
                    }
                    let (snap_opt, err_opt) = match snap_res {
                        Ok(png_path) => {
                            if let Some((ms, mn, len)) = fp {
                                ctl.html_snapshot_cache
                                    .borrow_mut()
                                    .insert((canon_done, ms, mn, len), png_path.clone());
                            }
                            (Some(png_path), None)
                        }
                        Err(err) => {
                            // Never cache failure permanently (`P1-8`).
                            (None, Some(err))
                        }
                    };
                    if let Some(ref mut st) = *ctl.html_detail_state.borrow_mut()
                        && st.generation == detail_gen
                    {
                        st.loading = false;
                        st.skeleton = skel;
                        st.snapshot_path = snap_opt;
                        st.error = err_opt;
                    }
                    ctl.bump_local();
                }
            });
        } else {
            let skel = read_html_skeleton_bounded(&canon, &display_name);
            let (snap_opt, err_opt) = match cached_snap {
                Some(p) => (Some(p), None),
                None => (
                    None,
                    Some("当前环境未运行无头快照进程，已展示有界 HTML 结构骨架".to_owned()),
                ),
            };
            if let Some(ref mut st) = *self.html_detail_state.borrow_mut()
                && st.generation == detail_gen
            {
                st.loading = false;
                st.skeleton = skel;
                st.snapshot_path = snap_opt;
                st.error = err_opt;
            }
            self.bump_local();
        }
    }

    pub fn close_html_detail(&self) {
        self.html_detail_gen
            .set(self.html_detail_gen.get().saturating_add(1));
        *self.html_detail_thread_scope.borrow_mut() = None;
        if self.html_detail_state.borrow_mut().take().is_some() {
            self.bump_local();
        }
    }

    // ---- Local Lazy Directory Tree & Preview ----

    fn sync_local_tree_root_preserving_preview(&self, root: &str) {
        if self.local_workspace_root.borrow().as_deref() != Some(root) {
            *self.local_workspace_root.borrow_mut() = Some(root.to_owned());
            self.loaded_dirs.borrow_mut().clear();
            self.expanded_dirs.borrow_mut().clear();
            self.loading_dirs.borrow_mut().clear();
            *self.local_tree_error.borrow_mut() = None;
        }
    }

    pub fn ensure_local_tree_root_loaded(&self, root: &str) {
        let changed_root = self.local_workspace_root.borrow().as_deref() != Some(root);
        if changed_root {
            self.sync_local_tree_root_preserving_preview(root);
            *self.local_preview.borrow_mut() = None;
            *self.local_preview_error.borrow_mut() = None;
            *self.selected_tree_path.borrow_mut() = None;
        }
        if !self.loaded_dirs.borrow().contains_key("")
            && !self.loading_dirs.borrow().contains("")
            && self.local_tree_error.borrow().is_none()
        {
            self.load_local_dir_sync(root, String::new());
        }
    }

    pub fn load_local_dir_sync(&self, root: &str, dir_rel: String) {
        let show_ignored = self.show_ignored_files.get_untracked();
        match list_workspace_dir_for_tree(Path::new(root), &dir_rel, show_ignored, None) {
            Ok(listing) => {
                if dir_rel.is_empty() {
                    *self.local_tree_error.borrow_mut() = None;
                }
                self.loaded_dirs.borrow_mut().insert(dir_rel, listing);
            }
            Err(err) => {
                if dir_rel.is_empty() {
                    *self.local_tree_error.borrow_mut() = Some(err.to_string());
                }
            }
        }
    }

    pub fn toggle_local_dir(&self, root: &str, dir_rel: String) {
        let collapsed = self.expanded_dirs.borrow_mut().remove(&dir_rel);
        if !collapsed {
            self.expanded_dirs.borrow_mut().insert(dir_rel.clone());
            if !self.loaded_dirs.borrow().contains_key(&dir_rel) {
                self.load_local_dir_sync(root, dir_rel);
            }
        }
        self.bump_local();
    }

    pub fn toggle_show_ignored(&self, root: &str) {
        let next = !self.show_ignored_files.get_untracked();
        self.show_ignored_files.set(next);
        if !next {
            self.expanded_dirs
                .borrow_mut()
                .retain(|dir| !dir.split('/').any(is_ignored_workspace_dir));
        }
        self.refresh_local_tree(root);
    }

    pub fn refresh_local_tree(&self, root: &str) {
        let expanded: Vec<String> = self.expanded_dirs.borrow().iter().cloned().collect();
        self.loaded_dirs.borrow_mut().clear();
        *self.local_tree_error.borrow_mut() = None;
        self.load_local_dir_sync(root, String::new());
        for dir in expanded {
            self.load_local_dir_sync(root, dir);
        }
        self.bump_local();
    }

    pub fn open_local_file_preview(&self, cx: &FeatureCtx, relative_path: String) {
        let root_opt = {
            let model = cx.store.model.borrow();
            if model.is_remote_composer_target() {
                None
            } else {
                model.active_thread_workspace().map(|w| w.path.clone())
            }
        };
        // P1-10: align `local_workspace_root` BEFORE storing `local_preview` so mounting
        // `Files(WorkspaceTree)` for the first time never mistakes it for a workspace switch and
        // wipes the freshly opened preview!
        if let Some(ref root) = root_opt
            && !root.trim().is_empty()
        {
            self.sync_local_tree_root_preserving_preview(root);
        }
        *self.selected_tree_path.borrow_mut() = Some(relative_path.clone());
        let res = match root_opt.as_deref() {
            Some(root) if !Path::new(&relative_path).is_absolute() => read_workspace_file_preview(
                Path::new(root),
                &relative_path,
                DEFAULT_MAX_FILE_PREVIEW_BYTES,
            ),
            other_root => read_artifact_markdown_preview(
                other_root.map(Path::new),
                &relative_path,
                DEFAULT_MAX_FILE_PREVIEW_BYTES,
            ),
        };
        match res {
            Ok(doc) => {
                *self.local_preview.borrow_mut() = Some(doc);
                *self.local_preview_error.borrow_mut() = None;
            }
            Err(err) => {
                *self.local_preview.borrow_mut() = None;
                *self.local_preview_error.borrow_mut() = Some(err.to_string());
            }
        }
        self.bump_local();
    }

    pub fn close_local_preview(&self) {
        *self.local_preview.borrow_mut() = None;
        *self.local_preview_error.borrow_mut() = None;
        self.bump_local();
    }

    // ---- Remote Workspace File Browser ----

    pub fn load_remote_dir(
        &self,
        cx: &FeatureCtx,
        host_id: String,
        shared_workspace_id: String,
        relative_path: String,
    ) {
        {
            let mut rb = self.remote_files.borrow_mut();
            let _ = rb.sync_scope(Some((host_id.clone(), shared_workspace_id.clone())));
            rb.current_dir = relative_path.clone();
            rb.dir_error = None;
            if rb.loaded_dirs.contains_key(&relative_path) {
                drop(rb);
                self.bump_local();
                return;
            }
            rb.loading_dir = Some(relative_path.clone());
        }
        dispatch_load_remote_dir(cx, host_id, shared_workspace_id, relative_path);
        self.bump_local();
    }

    pub fn refresh_remote_dir(
        &self,
        cx: &FeatureCtx,
        host_id: String,
        shared_workspace_id: String,
        relative_path: String,
    ) {
        {
            let mut rb = self.remote_files.borrow_mut();
            let _ = rb.sync_scope(Some((host_id.clone(), shared_workspace_id.clone())));
            rb.loaded_dirs.remove(&relative_path);
            rb.permission_denied = false;
            rb.dir_error = None;
            rb.loading_dir = Some(relative_path.clone());
        }
        dispatch_load_remote_dir(cx, host_id, shared_workspace_id, relative_path);
        self.bump_local();
    }

    pub fn open_remote_file(
        &self,
        cx: &FeatureCtx,
        host_id: String,
        shared_workspace_id: String,
        relative_path: String,
    ) {
        {
            let mut rb = self.remote_files.borrow_mut();
            let _ = rb.sync_scope(Some((host_id.clone(), shared_workspace_id.clone())));
            rb.selected_file_path = Some(relative_path.clone());
            rb.preview_loading_path = Some(relative_path.clone());
            rb.preview_error = None;
            rb.preview_file = None;
        }
        dispatch_read_remote_file(cx, host_id, shared_workspace_id, relative_path);
        self.bump_local();
    }

    pub fn close_remote_preview(&self) {
        self.remote_files.borrow_mut().clear_preview();
        self.bump_local();
    }

    // ---- Session Context View-Only Dismiss ----

    pub fn dismiss_context_item(&self, scope: String, key: String) {
        self.dismissed_context_keys
            .borrow_mut()
            .entry(scope)
            .or_default()
            .insert(key);
        self.bump_local();
    }

    pub fn restore_dismissed_context(&self, scope: &str) {
        if self
            .dismissed_context_keys
            .borrow_mut()
            .remove(scope)
            .is_some()
        {
            self.bump_local();
        }
    }

    // ---- Clipboard & Toast Helper ----

    pub fn copy_text_with_toast(
        &self,
        cx: &FeatureCtx,
        copied_key: String,
        text: String,
        toast_msg: &str,
    ) {
        if nsh_core::element::try_os().is_some() {
            let _ = set_clipboard_text(text);
        }
        *self.copied_key.borrow_mut() = Some(copied_key);
        show_workspace_toast(&cx.store, ToastTone::Success, toast_msg);
        self.bump_local();
    }
}

/// One-time root installation hook for WO-211 (`install_all` in `features/mod.rs`).
///
/// Wires:
/// 1. `ShellFocusRegion::RightPanel` real F6 focus consumer (returns `false` when unmounted);
/// 2. `PREFLIGHT_SLOT_DIFF_ANNOTATIONS` independent Diff preflight reviewer (works even when the
///    right inspector panel is closed, and never disturbs `PREFLIGHT_SLOT_MESSAGE_ANNOTATIONS`);
/// 3. `register_intent_handler("workspace-211", ...)` for workspace custom & route intents;
/// 4. `register_event_observer("workspace-211", ...)` for remote workspace dir/file/changes,
///    peer revocation/removal, `LibraryInspector` pages, and draft invalidation;
/// 5. `palette_commands` right-panel commands.
pub fn install(cx: &FeatureCtx) {
    let ctl = controller_for_store(&cx.store);

    // 1. Register real F6 focus consumer for `ShellFocusRegion::RightPanel`.
    {
        let ctl_focus = Rc::clone(&ctl);
        let ui_focus = Rc::clone(&cx.store);
        cx.register_focus_region_consumer(ShellFocusRegion::RightPanel, move || {
            ctl_focus.focus_right_panel(&ui_focus)
        });
    }

    // 2. Register independent `PREFLIGHT_SLOT_DIFF_ANNOTATIONS` slot.
    {
        let reviewer: Rc<dyn PreflightReviewPort> = Rc::new(DiffPreflightReviewer::new(
            Rc::clone(&ctl.preflight),
            Some(&cx.store),
        ));
        cx.register_preflight_reviewer(PREFLIGHT_SLOT_DIFF_ANNOTATIONS, reviewer);
    }

    // 3. Register workspace intent handler (`"workspace-211"`).
    {
        let ctl_intent = Rc::clone(&ctl);
        let cx_intent = cx.clone();
        cx.register_intent_handler("workspace-211", move |ui, intent| match intent {
            UiIntent::Custom {
                domain,
                action,
                payload,
            } if *domain == "workspace-211" || *domain == "workspace" => match action.as_str() {
                "open_review_pending" => {
                    ctl_intent.remember_review_sub(ReviewSubTab::Pending);
                    cx_intent.dispatch(UiIntent::OpenRightRoute(RightPanelRoute::Review(
                        ReviewSubTab::Pending,
                    )));
                    true
                }
                "open_review_diff" => {
                    ctl_intent.remember_review_sub(ReviewSubTab::Diff);
                    ctl_intent
                        .diff_section_mode
                        .set(DiffSectionMode::ConfirmedChanges);
                    cx_intent.dispatch(UiIntent::OpenRightRoute(RightPanelRoute::Review(
                        ReviewSubTab::Diff,
                    )));
                    true
                }
                "open_review_git" => {
                    ctl_intent.remember_review_sub(ReviewSubTab::Diff);
                    ctl_intent.set_diff_section_mode(DiffSectionMode::WorktreeGit, &cx_intent);
                    cx_intent.dispatch(UiIntent::OpenRightRoute(RightPanelRoute::Review(
                        ReviewSubTab::Diff,
                    )));
                    true
                }
                "open_files_library" => {
                    ctl_intent.remember_files_sub(FilesSubTab::Library);
                    cx_intent.dispatch(UiIntent::OpenRightRoute(RightPanelRoute::Files(
                        FilesSubTab::Library,
                    )));
                    true
                }
                "open_files_tree" => {
                    ctl_intent.remember_files_sub(FilesSubTab::WorkspaceTree);
                    cx_intent.dispatch(UiIntent::OpenRightRoute(RightPanelRoute::Files(
                        FilesSubTab::WorkspaceTree,
                    )));
                    true
                }
                "open_session_context" => {
                    ctl_intent.remember_session_sub(SessionSubTab::Context);
                    cx_intent.dispatch(UiIntent::OpenRightRoute(RightPanelRoute::Session(
                        SessionSubTab::Context,
                    )));
                    true
                }
                "open_session_background" => {
                    ctl_intent.remember_session_sub(SessionSubTab::Background);
                    cx_intent.dispatch(UiIntent::OpenRightRoute(RightPanelRoute::Session(
                        SessionSubTab::Background,
                    )));
                    true
                }
                "toggle_right_panel" => {
                    if ui.signals.right_panel_open.get_untracked() {
                        cx_intent.dispatch(UiIntent::CloseRightPanel);
                    } else {
                        let route = ui.signals.right_panel_route.get_untracked();
                        cx_intent.dispatch(UiIntent::OpenRightRoute(route));
                    }
                    true
                }
                "preview_artifact" => {
                    if let Some(raw_path) = payload.clone() {
                        ctl_intent.remember_files_sub(FilesSubTab::WorkspaceTree);
                        ctl_intent.open_local_file_preview(&cx_intent, raw_path);
                        cx_intent.dispatch(UiIntent::OpenRightRoute(RightPanelRoute::Files(
                            FilesSubTab::WorkspaceTree,
                        )));
                        true
                    } else {
                        false
                    }
                }
                "focus_change_path" => {
                    *ctl_intent.focus_change_path.borrow_mut() = payload.clone();
                    ctl_intent.remember_review_sub(ReviewSubTab::Diff);
                    ctl_intent
                        .diff_section_mode
                        .set(DiffSectionMode::ConfirmedChanges);
                    cx_intent.dispatch(UiIntent::OpenRightRoute(RightPanelRoute::Review(
                        ReviewSubTab::Diff,
                    )));
                    true
                }
                "refresh_git" => {
                    ctl_intent.refresh_git(&cx_intent, None);
                    true
                }
                _ => false,
            },
            UiIntent::OpenRightRoute(route) => {
                match *route {
                    RightPanelRoute::Review(sub) => ctl_intent.remember_review_sub(sub),
                    RightPanelRoute::Files(sub) => ctl_intent.remember_files_sub(sub),
                    RightPanelRoute::Session(sub) => ctl_intent.remember_session_sub(sub),
                    RightPanelRoute::Scratchpad => {}
                }
                false
            }
            UiIntent::MutateDraft { target_owner, .. } => {
                let key = target_owner.clone().unwrap_or_else(|| {
                    ui.model
                        .borrow()
                        .active_composer_draft_key()
                        .unwrap_or_default()
                });
                ctl_intent.preflight.invalidate_draft(&key);
                false
            }
            _ => false,
        });
    }

    // 4. Register workspace CoreEvent observer (`"workspace-211"`).
    {
        let ctl_obs = Rc::clone(&ctl);
        let cx_obs = cx.clone();
        cx.register_event_observer("workspace-211", move |ui, event| match event {
            CoreEvent::RemoteWorkspaceDirLoaded {
                host_id,
                shared_workspace_id,
                relative_path,
                entries,
            } => {
                if ctl_obs.remote_files.borrow_mut().apply_dir_loaded(
                    host_id,
                    shared_workspace_id,
                    relative_path.clone(),
                    entries.clone(),
                ) {
                    ctl_obs.bump_local();
                }
            }
            CoreEvent::RemoteWorkspaceFileLoaded {
                host_id,
                shared_workspace_id,
                relative_path,
                content,
                total_bytes,
                truncated,
                is_binary,
            } => {
                if ctl_obs.remote_files.borrow_mut().apply_file_loaded(
                    host_id,
                    shared_workspace_id,
                    relative_path.clone(),
                    content.clone(),
                    *total_bytes,
                    *truncated,
                    *is_binary,
                ) {
                    ctl_obs.bump_local();
                }
            }
            CoreEvent::RemoteThreadOpened {
                host_id, thread, ..
            } => {
                // P1-4: proactively load remote thread changes (or record permission denial)
                // whenever a remote thread opens.
                let _ = ctl_obs.request_remote_thread_changes_for(
                    &cx_obs,
                    host_id,
                    &thread.shared_workspace_id,
                    &thread.thread_id,
                );
            }
            CoreEvent::RemoteThreadClosed { host_id, thread_id } => {
                let mut req_key = ctl_obs.requested_remote_changes_key.borrow_mut();
                if req_key
                    .as_ref()
                    .is_some_and(|(h, t)| h == host_id && t == thread_id)
                {
                    *req_key = None;
                }
                drop(req_key);
                let mut denied = ctl_obs.remote_changes_denied.borrow_mut();
                if denied
                    .as_ref()
                    .is_some_and(|(h, t)| h == host_id && t == thread_id)
                {
                    *denied = None;
                    drop(denied);
                    ctl_obs.bump_local();
                }
            }
            CoreEvent::RemoteThreadChangesLoaded {
                host_id, thread_id, ..
            } => {
                // Allow a subsequent visit to `Review(Diff)` to refresh remote changes if we are
                // not currently viewing `Review(Diff)` (while avoiding re-trigger loops when
                // `workspace_rev` bumps during an active Diff view, `§3-3`).
                let viewing_diff = ui.signals.right_panel_open.get_untracked()
                    && ui.signals.right_panel_route.get_untracked()
                        == RightPanelRoute::Review(ReviewSubTab::Diff);
                if !viewing_diff {
                    let clear_req = ctl_obs
                        .requested_remote_changes_key
                        .borrow()
                        .as_ref()
                        .is_some_and(|(h, t)| h == host_id && t == thread_id);
                    if clear_req {
                        *ctl_obs.requested_remote_changes_key.borrow_mut() = None;
                    }
                }
                let mut denied = ctl_obs.remote_changes_denied.borrow_mut();
                if denied
                    .as_ref()
                    .is_some_and(|(h, t)| h == host_id && t == thread_id)
                {
                    *denied = None;
                    drop(denied);
                    ctl_obs.bump_local();
                }
            }
            CoreEvent::RemoteInteractionResolved {
                host_id,
                thread_id,
                interaction_id,
                ..
            } => {
                let mut submitting = ctl_obs.pending_submitting.borrow_mut();
                let cleared_submit = submitting.as_ref().is_some_and(|k| {
                    k.remote
                        && k.host == *host_id
                        && k.thread == *thread_id
                        && k.interaction == *interaction_id
                });
                if cleared_submit {
                    *submitting = None;
                }
                drop(submitting);
                let mut cmp = ctl_obs.pending_compare.borrow_mut();
                let cleared_primary = cmp.primary.as_ref().is_some_and(|r| {
                    r.key.remote
                        && r.key.host == *host_id
                        && r.key.thread == *thread_id
                        && r.key.interaction == *interaction_id
                });
                if cleared_primary {
                    cmp.primary = None;
                }
                drop(cmp);
                if cleared_submit || cleared_primary {
                    ctl_obs.bump_local();
                }
            }
            CoreEvent::PairedPeerRevocationUpdated {
                host_id,
                revoked: true,
                ..
            }
            | CoreEvent::PairedPeerRemoved { host_id, .. } => {
                let mut changed = ctl_obs.remote_files.borrow_mut().clear_if_host(host_id);
                let clear_req_key = ctl_obs
                    .requested_remote_changes_key
                    .borrow()
                    .as_ref()
                    .is_some_and(|(h, _)| h == host_id);
                if clear_req_key {
                    *ctl_obs.requested_remote_changes_key.borrow_mut() = None;
                    changed = true;
                }
                let clear_denied = ctl_obs
                    .remote_changes_denied
                    .borrow()
                    .as_ref()
                    .is_some_and(|(h, _)| h == host_id);
                if clear_denied {
                    *ctl_obs.remote_changes_denied.borrow_mut() = None;
                    changed = true;
                }
                if changed {
                    ctl_obs.bump_local();
                }
            }
            CoreEvent::Error { operation, message } => {
                // P1-4 & P2-3: parse exact `(host, target)` from `operation` independently of
                // `remote_files.scope` so errors never misattribute across hosts or get dropped
                // when `WorkspaceTree` has never been opened.
                if let Some((h, sw)) = parse_remote_op_pair(operation, "LoadRemoteWorkspaceDir(") {
                    if ctl_obs
                        .remote_files
                        .borrow_mut()
                        .apply_dir_error(&h, &sw, message)
                    {
                        ctl_obs.bump_local();
                    }
                } else if let Some((h, sw)) =
                    parse_remote_op_pair(operation, "ReadRemoteWorkspaceFile(")
                {
                    if ctl_obs
                        .remote_files
                        .borrow_mut()
                        .apply_file_error(&h, &sw, message)
                    {
                        ctl_obs.bump_local();
                    }
                } else if let Some((h, tid)) =
                    parse_remote_op_pair(operation, "LoadRemoteThreadChanges(")
                {
                    let mut req_key = ctl_obs.requested_remote_changes_key.borrow_mut();
                    if req_key
                        .as_ref()
                        .is_some_and(|(rh, rt)| rh == &h && rt == &tid)
                    {
                        *req_key = None;
                    }
                    drop(req_key);
                    if is_permission_denied_message(message) {
                        *ctl_obs.remote_changes_denied.borrow_mut() = Some((h, tid));
                        ctl_obs.bump_local();
                    }
                } else if operation.contains("LoadOlderTranscriptPage")
                    || operation.contains("LoadNewerTranscriptPage")
                {
                    ctl_obs.clear_library_history_loading();
                } else if operation.contains("ResolveRemoteInteraction")
                    && ctl_obs.pending_submitting.borrow_mut().take().is_some()
                {
                    ctl_obs.bump_local();
                }
            }
            CoreEvent::OlderTranscriptPageLoaded(_) | CoreEvent::NewerTranscriptPageLoaded(_) => {
                // Consume ONLY pages explicitly routed to `PageConsumer::LibraryInspector` by
                // `205`'s reducer (which stores them in `ui.transient.library_inspector_page`
                // without mutating `PageConsumer::Transcript` or `thread.transcript`).
                let inspector_page = ui.transient.borrow_mut().library_inspector_page.take();
                if let Some(page) = inspector_page {
                    ctl_obs.ingest_inspector_page(page);
                } else {
                    ctl_obs.clear_library_history_loading();
                }
            }
            CoreEvent::TurnChangesUpdated { thread_id, .. } => {
                // P1-2 & P1-5: bump preflight git epoch and refresh WorktreeGit snapshot if active.
                ctl_obs.preflight.bump_git_epoch();
                ctl_obs
                    .marked_changes_read_threads
                    .borrow_mut()
                    .remove(thread_id);
                let matches_git_thread = ctl_obs
                    .git_snapshot_scope
                    .borrow()
                    .as_ref()
                    .is_some_and(|(tid, _)| tid == thread_id);
                if matches_git_thread {
                    *ctl_obs.git_snapshot.borrow_mut() = None;
                    *ctl_obs.git_refreshing_scope.borrow_mut() = None;
                }
                if !ctl_obs.ensure_worktree_git_loaded_if_needed(&cx_obs) {
                    ctl_obs.bump_local();
                }
            }
            CoreEvent::DraftSaved { draft_key, .. } => {
                ctl_obs.preflight.invalidate_draft(draft_key);
            }
            _ => {}
        });
    }

    // 5. Register right-panel palette commands for `Ctrl+K` (`213`).
    let commands = [
        PaletteCommandSpec {
            id: "workspace-211:open_review_pending",
            title: "打开右栏 · 审阅（待处理审批）",
            subtitle: "查看跨会话待审批与待回答列表及对照视图",
            category: "右栏工作区",
            shortcut_hint: None,
            keywords: &["review", "pending", "approval", "审阅", "待处理", "审批"],
        },
        PaletteCommandSpec {
            id: "workspace-211:open_review_diff",
            title: "打开右栏 · 审阅（改动与 Diff）",
            subtitle: "查看当前会话已确认改动与 Worktree Git Diff 批注",
            category: "右栏工作区",
            shortcut_hint: None,
            keywords: &["diff", "changes", "git", "改动", "差异", "批注"],
        },
        PaletteCommandSpec {
            id: "workspace-211:open_review_git",
            title: "打开右栏 · 工作区 Git 状态",
            subtitle: "查看未暂存 / 已暂存 / 冲突 / 未跟踪文件并按行批注",
            category: "右栏工作区",
            shortcut_hint: None,
            keywords: &["git", "worktree", "status", "暂存", "工作区"],
        },
        PaletteCommandSpec {
            id: "workspace-211:open_files_library",
            title: "打开右栏 · 会话资源库",
            subtitle: "浏览当前会话产生与引用的媒体缩略图、HTML 快照与文件",
            category: "右栏工作区",
            shortcut_hint: None,
            keywords: &["files", "library", "media", "资源库", "媒体", "附件"],
        },
        PaletteCommandSpec {
            id: "workspace-211:open_files_tree",
            title: "打开右栏 · 工作区目录",
            subtitle: "按需只读浏览本机或授权远端工作区文件树",
            category: "右栏工作区",
            shortcut_hint: None,
            keywords: &["tree", "directory", "explorer", "目录", "文件树", "远端"],
        },
        PaletteCommandSpec {
            id: "workspace-211:open_session_context",
            title: "打开右栏 · 会话上下文",
            subtitle: "查看 Token 窗口分布、挂载上下文、父子会话与快捷操作",
            category: "右栏工作区",
            shortcut_hint: None,
            keywords: &["session", "context", "token", "上下文", "会话"],
        },
        PaletteCommandSpec {
            id: "workspace-211:open_session_background",
            title: "打开右栏 · 后台任务与子代理",
            subtitle: "查看运行中工具、后台任务及子代理状态",
            category: "右栏工作区",
            shortcut_hint: None,
            keywords: &["background", "subagent", "task", "后台", "子代理"],
        },
        PaletteCommandSpec {
            id: "workspace-211:toggle_right_panel",
            title: "切换右栏工作区开关",
            subtitle: "展开或关闭右侧 440 DIP 检查器面板",
            category: "右栏工作区",
            shortcut_hint: None,
            keywords: &["panel", "inspector", "toggle", "右栏", "工作区"],
        },
    ];
    for spec in commands {
        cx.ports.palette_commands.register(spec);
    }
}

/// Mounts the right inspector panel slot ONCE into `shell/layout.rs`.
pub fn mount(cx: FeatureCtx) -> AnyElement {
    let ctl = controller_for_store(&cx.store);
    shell::mount_workspace_shell(cx, ctl)
}
