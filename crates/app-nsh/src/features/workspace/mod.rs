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
use std::collections::{BTreeMap, BTreeSet, HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::rc::{Rc, Weak};

use nsh_core::prelude::*;
use workbench_core::command::{CoreEvent, UiCommand};
use workbench_core::layout::RightPanelTab;
use workbench_core::model::files::list_workspace_dir_for_tree;
use workbench_core::model::{
    DEFAULT_MAX_FILE_PREVIEW_BYTES, FilePreviewDocument, PendingInteractionKind, TranscriptPage,
    WorkspaceDirListing, is_ignored_workspace_dir, read_artifact_markdown_preview,
    read_workspace_file_preview,
};

use crate::contracts::ports::{
    ACTION_DOMAIN_WORKSPACE, ACTION_INSPECT_APPROVAL, InspectApprovalPayload, PageOutcomeKind,
};
use crate::contracts::{
    DraftMutation, FeatureCtx, FilesSubTab, PREFLIGHT_SLOT_DIFF_ANNOTATIONS, PageConsumer,
    PaletteCommandSpec, PreflightReviewPort, ReviewSubTab, RightPanelRoute, SessionSubTab,
    UiIntent,
};
use crate::shell::shortcuts::ShellFocusRegion;
use crate::store::{
    ActivePageRequest, PageCoordinatorState, PageDirection, SharedInteractionKey,
    SharedSubmissionState, UiStore,
};
use crate::theme::{TOAST_DEFAULT_DURATION, ToastTone};

use self::diff_preflight::{
    DiffAnchor, DiffAnchorCheckResult, DiffAnchorVerifier, DiffPreflightCoordinator,
    DiffPreflightReviewer, GitRow, GitSnapshot, anchor_root_matches_authoritative_root,
    git_snapshot, resolve_authoritative_worktree_root_from_model,
    verify_anchor_root_disk_canonical_blocking,
};
use self::files_library::{
    HtmlDetailState, LibraryFilter, LibraryTargetKey, active_library_target_key,
    load_or_capture_html_snapshot_blocking, local_library_target_key_for_thread,
    precheck_html_preview_input_syntax, read_html_skeleton_bounded,
    resolve_html_preview_with_fingerprint_blocking,
};
use self::files_tree::{
    RemoteFileBrowserState, dispatch_load_remote_dir, dispatch_read_remote_file,
    is_permission_denied_message,
};
use self::review_diff::DiffSectionMode;
use self::review_pending::{
    PendingCompareState, PendingRequest, PendingTarget, collect_pending_requests,
    decode_inspect_approval_payload, find_pending_request_by_quad,
};

/// Upper bound on retained submitted rejection-reason backups to guarantee bounded memory even if
/// approvals settle purely via snapshots without individual resolution events (`D08`).
const MAX_SUBMITTED_PENDING_REASON_BACKUPS: usize = 256;

/// Returns `true` when `PageCoordinatorState` still tracks ANY valid active, pending-dispatch, or
/// queued `PageConsumer::LibraryInspector` request (`C02`, `F06`).
pub(crate) fn coord_has_any_inspector_work(coord: &PageCoordinatorState) -> bool {
    let is_valid_inspector = |r: &ActivePageRequest| {
        r.consumer == PageConsumer::LibraryInspector
            && coord.is_generation_valid(r.consumer, r.direction, r.generation)
    };
    coord
        .older_in_flight
        .as_ref()
        .is_some_and(is_valid_inspector)
        || coord
            .older_pending_dispatch
            .as_ref()
            .is_some_and(is_valid_inspector)
        || coord
            .queued_older_inspector
            .as_ref()
            .is_some_and(is_valid_inspector)
        || coord
            .extra_queued_older_inspector
            .iter()
            .any(is_valid_inspector)
        || coord
            .newer_in_flight
            .as_ref()
            .is_some_and(is_valid_inspector)
        || coord
            .newer_pending_dispatch
            .as_ref()
            .is_some_and(is_valid_inspector)
        || coord
            .queued_newer_inspector
            .as_ref()
            .is_some_and(is_valid_inspector)
        || coord
            .extra_queued_newer_inspector
            .iter()
            .any(is_valid_inspector)
}

/// Returns `true` when `PageCoordinatorState` still tracks a valid active, pending-dispatch, or
/// queued `PageConsumer::LibraryInspector` older-page request for `(thread_id, generation)`
/// (`C02`, `F06`).
pub(crate) fn coord_has_inspector_older_generation(
    coord: &PageCoordinatorState,
    thread_id: &str,
    generation: u64,
) -> bool {
    let matches = |r: &ActivePageRequest| {
        r.consumer == PageConsumer::LibraryInspector
            && r.host_id.is_none()
            && r.thread_id == thread_id
            && r.direction == PageDirection::Older
            && r.generation == generation
            && coord.is_generation_valid(r.consumer, r.direction, r.generation)
    };
    coord.older_in_flight.as_ref().is_some_and(matches)
        || coord.older_pending_dispatch.as_ref().is_some_and(matches)
        || coord.queued_older_inspector.as_ref().is_some_and(matches)
        || coord.extra_queued_older_inspector.iter().any(matches)
}

/// Returns the latest valid coordinator `generation` among active/pending/queued
/// `PageConsumer::LibraryInspector` older-page requests matching `(thread_id, cursor_seq)`
/// (`C02`, `F06`).
pub(crate) fn coord_find_inspector_older_generation(
    coord: &PageCoordinatorState,
    thread_id: &str,
    cursor_seq: i64,
) -> Option<u64> {
    let matches = |r: &ActivePageRequest| {
        r.consumer == PageConsumer::LibraryInspector
            && r.host_id.is_none()
            && r.thread_id == thread_id
            && r.direction == PageDirection::Older
            && r.cursor_seq == cursor_seq
            && coord.is_generation_valid(r.consumer, r.direction, r.generation)
    };
    coord
        .older_in_flight
        .iter()
        .chain(coord.older_pending_dispatch.iter())
        .chain(coord.queued_older_inspector.iter())
        .chain(coord.extra_queued_older_inspector.iter())
        .filter(|r| matches(r))
        .map(|r| r.generation)
        .max()
}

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
        if existing.store_weak.borrow().is_none() {
            *existing.store_weak.borrow_mut() = Some(Rc::downgrade(store));
        }
        return existing;
    }
    let ctl = Rc::new(WorkspaceController::new());
    *ctl.store_weak.borrow_mut() = Some(Rc::downgrade(store));
    ctl.bind_task_owner(store.app_owner);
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

/// Snapshot of a Diff annotation captured before background Git re-verification so late
/// results never overwrite newer user edits, rebinds, or deletions (`P1-09`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct DiffAnnotationCheckInput {
    pub(crate) ann_id: String,
    pub(crate) source_start: usize,
    pub(crate) source_end: usize,
    pub(crate) quote: String,
    pub(crate) anchor: DiffAnchor,
}

impl DiffAnnotationCheckInput {
    pub(crate) fn from_annotation(
        ann: &workbench_core::model::DraftAnnotation,
        anchor: DiffAnchor,
    ) -> Self {
        Self {
            ann_id: ann.id.clone(),
            source_start: ann.source_start,
            source_end: ann.source_end,
            quote: ann.quote.clone(),
            anchor,
        }
    }

    fn matches_live_anchor(
        &self,
        live_ann: &workbench_core::model::DraftAnnotation,
        live_anchor: &DiffAnchor,
    ) -> bool {
        live_ann.id == self.ann_id
            && live_ann.source_start == self.source_start
            && live_ann.source_end == self.source_end
            && live_ann.quote == self.quote
            && live_anchor.thread == self.anchor.thread
            && live_anchor.root == self.anchor.root
            && live_anchor.path == self.anchor.path
            && live_anchor.base == self.anchor.base
            && live_anchor.group == self.anchor.group
            && live_anchor.old == self.anchor.old
            && live_anchor.number == self.anchor.number
            && live_anchor.original == self.anchor.original
    }
}

/// Active `PageConsumer::LibraryInspector` history loading state scoped strictly to its exact
/// [`LibraryTargetKey`], cursor, and coordinator generation (`P1-10`, `P2-03`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LibraryHistoryLoadingState {
    pub target: LibraryTargetKey,
    pub before_seq: i64,
    pub generation: u64,
}

/// RAII cleanup guard ensuring canceled/dropped Worktree Git refresh tasks ALWAYS clear
/// `git_refreshing_scope` and bump `local_rev` (`P1-08`).
pub(crate) struct GitRefreshGuard {
    ctl: Rc<WorkspaceController>,
    req_gen: u64,
    armed: bool,
}

impl GitRefreshGuard {
    pub(crate) fn new(ctl: Rc<WorkspaceController>, req_gen: u64) -> Self {
        Self {
            ctl,
            req_gen,
            armed: true,
        }
    }

    pub(crate) fn disarm(&mut self) {
        self.armed = false;
    }
}

impl Drop for GitRefreshGuard {
    fn drop(&mut self) {
        if !self.armed {
            return;
        }
        if self.ctl.git_request_gen.get() == self.req_gen
            && self.ctl.git_refreshing_scope.borrow_mut().take().is_some()
        {
            self.ctl.bump_local();
        }
    }
}

/// RAII cleanup guard ensuring canceled/dropped HTML detail preview tasks ALWAYS clear
/// `html_detail_state.loading` and bump `local_rev` (`P1-08`).
pub(crate) struct HtmlDetailLoadGuard {
    ctl: Rc<WorkspaceController>,
    detail_gen: u64,
    armed: bool,
}

impl HtmlDetailLoadGuard {
    pub(crate) fn new(ctl: Rc<WorkspaceController>, detail_gen: u64) -> Self {
        Self {
            ctl,
            detail_gen,
            armed: true,
        }
    }

    pub(crate) fn disarm(&mut self) {
        self.armed = false;
    }
}

impl Drop for HtmlDetailLoadGuard {
    fn drop(&mut self) {
        if !self.armed {
            return;
        }
        if self.ctl.html_detail_gen.get() != self.detail_gen {
            return;
        }
        let mut changed = false;
        if let Some(ref mut st) = *self.ctl.html_detail_state.borrow_mut()
            && st.generation == self.detail_gen
            && st.loading
        {
            st.loading = false;
            if st.error.is_none() {
                st.error = Some("HTML 预览后台任务已中断，请点击重试".to_owned());
            }
            changed = true;
        }
        if changed {
            self.ctl.bump_local();
        }
    }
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

    /// Stable long-lived NSH Owner used to spawn async tasks (Git refresh, HTML preview, Diff
    /// preflight) so inner `dynamic` re-renders never cancel active work (`P1-08`).
    pub task_owner: RefCell<Option<Owner>>,
    /// Weak handle back to the owning `UiStore` for lock-free on-demand reconciliation (e.g.
    /// restoring backed-up rejection notes when an async approval attempt fails without going
    /// through `CoreEvent` observers, `N05`).
    pub store_weak: RefCell<Option<Weak<UiStore>>>,

    /// Last remembered sub-tab per permanent top-level tab.
    pub last_review_sub: RefCell<ReviewSubTab>,
    pub last_files_sub: RefCell<FilesSubTab>,
    pub last_session_sub: RefCell<SessionSubTab>,

    /// Real F6 focus target when right panel is mounted; cleared on `cleanup`.
    pub mounted_panel_count: Cell<usize>,
    pub mounted_focus_ref: RefCell<Option<ElementRef>>,

    /// Independent Diff annotation preflight reviewer coordinator (works even when panel closed).
    pub preflight: Rc<DiffPreflightCoordinator>,

    /// Pending approval/question selection, Compare View, and per-target rejection drafts (`P1-7`).
    /// Submission locking is unified in `UiStore::shared_interaction_submissions` (`P1-07`).
    pub pending_compare: RefCell<PendingCompareState>,
    pub pending_expanded_reason: RefCell<Option<PendingTarget>>,
    pub pending_reason_drafts: RefCell<BTreeMap<PendingTarget, String>>,
    /// Backups of submitted rejection reason notes keyed by [`SharedInteractionKey`] so async
    /// backpressure exhaustion, disconnect, withdrawal, or `CoreEvent::Error` restores the note
    /// whenever the user has not typed a newer edit, cleared on `InteractionResolved` or snapshot
    /// disappearance (`N05`, `D08`).
    pub submitted_pending_reason_backups:
        RefCell<HashMap<SharedInteractionKey, (PendingTarget, Option<u64>, String)>>,
    /// Insertion order for bounded eviction of [`Self::submitted_pending_reason_backups`] (`D08`).
    submitted_pending_reason_backup_order: RefCell<VecDeque<SharedInteractionKey>>,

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

    /// Isolated `PageConsumer::LibraryInspector` history pages keyed strictly by
    /// [`LibraryTargetKey`] (never touches main transcript or crosses local/remote/host scopes),
    /// single-flight pagination guard (`P2-03`, `P2-14`), and async HTML detail state (`P1-8`, `P1-10`).
    pub inspector_pages: RefCell<BTreeMap<LibraryTargetKey, Vec<TranscriptPage>>>,
    pub library_history_loading: RefCell<Option<LibraryHistoryLoadingState>>,
    pub html_detail_state: RefCell<Option<HtmlDetailState>>,
    pub html_detail_target_scope: RefCell<Option<LibraryTargetKey>>,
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
            task_owner: RefCell::new(None),
            store_weak: RefCell::new(None),
            last_review_sub: RefCell::new(ReviewSubTab::Pending),
            last_files_sub: RefCell::new(FilesSubTab::Library),
            last_session_sub: RefCell::new(SessionSubTab::Context),
            mounted_panel_count: Cell::new(0),
            mounted_focus_ref: RefCell::new(None),
            preflight: Rc::new(DiffPreflightCoordinator::default()),
            pending_compare: RefCell::new(PendingCompareState::default()),
            pending_expanded_reason: RefCell::new(None),
            pending_reason_drafts: RefCell::new(BTreeMap::new()),
            submitted_pending_reason_backups: RefCell::new(HashMap::new()),
            submitted_pending_reason_backup_order: RefCell::new(VecDeque::new()),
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
            inspector_pages: RefCell::new(BTreeMap::new()),
            library_history_loading: RefCell::new(None),
            html_detail_state: RefCell::new(None),
            html_detail_target_scope: RefCell::new(None),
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

    pub fn bind_task_owner(&self, owner: Owner) {
        *self.task_owner.borrow_mut() = Some(owner);
        self.preflight.set_task_owner(owner);
    }

    fn spawn_on_stable_owner<F>(&self, ui: &UiStore, fut: F)
    where
        F: std::future::Future<Output = ()> + 'static,
    {
        let owner = self.task_owner.borrow().unwrap_or(ui.app_owner);
        owner.run(move || {
            let _task = spawn(fut);
        });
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

    /// Reconciles active-thread-scoped caches whenever `active_thread` or workspace changes
    /// (`P1-5`, `P1-10`). Uses complete [`LibraryTargetKey`] so local & remote same-ID threads
    /// NEVER share HTML detail or history loading state.
    pub fn sync_on_active_thread_change(&self, cx: &FeatureCtx) {
        let mut changed = self.sync_git_scope(&cx.store);
        let active_target = active_library_target_key(&cx.store.model.borrow());

        let stale_html_detail = self.html_detail_state.borrow().is_some()
            && *self.html_detail_target_scope.borrow() != active_target;
        if stale_html_detail {
            self.html_detail_gen
                .set(self.html_detail_gen.get().saturating_add(1));
            *self.html_detail_state.borrow_mut() = None;
            *self.html_detail_target_scope.borrow_mut() = None;
            changed = true;
        }

        let loading_mismatch = self
            .library_history_loading
            .borrow()
            .as_ref()
            .is_some_and(|st| active_target.as_ref() != Some(&st.target));
        if loading_mismatch {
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

    fn remove_pending_reason_backup(
        &self,
        shared_key: &SharedInteractionKey,
    ) -> Option<(PendingTarget, Option<u64>, String)> {
        let removed = self
            .submitted_pending_reason_backups
            .borrow_mut()
            .remove(shared_key);
        if removed.is_some() {
            self.submitted_pending_reason_backup_order
                .borrow_mut()
                .retain(|k| k != shared_key);
        }
        removed
    }

    fn reconcile_failed_pending_reason_for_key(&self, key: &PendingTarget) {
        let shared_key = key.to_shared_interaction_key();
        if !self
            .submitted_pending_reason_backups
            .borrow()
            .contains_key(&shared_key)
        {
            return;
        }
        let Some(ui) = self.store_weak.borrow().as_ref().and_then(Weak::upgrade) else {
            return;
        };
        let state = ui.interaction_submission_state(&shared_key);
        let (should_restore, should_drop_resolved) = match state {
            Some(SharedSubmissionState::Failed(_)) => (true, false),
            None => {
                let is_live = key.is_live_approval(&ui.model.borrow());
                (is_live, !is_live)
            }
            Some(SharedSubmissionState::InFlight) => (false, false),
        };
        if should_drop_resolved {
            // D08: approval settled via authoritative snapshot disappearance without a separate
            // resolution event -> permanently reclaim the backup so it never leaks.
            let _ = self.remove_pending_reason_backup(&shared_key);
            return;
        }
        if !should_restore {
            return;
        }
        let Some((target, _token, note)) = self.remove_pending_reason_backup(&shared_key) else {
            return;
        };
        let mut drafts = self.pending_reason_drafts.borrow_mut();
        let user_has_newer_edit = drafts
            .get(key)
            .or_else(|| drafts.get(&target))
            .is_some_and(|existing| !existing.trim().is_empty());
        if !user_has_newer_edit && !note.trim().is_empty() {
            drafts.insert(key.clone(), note);
        }
    }

    pub fn pending_reason_draft_for(&self, key: &PendingTarget) -> String {
        self.reconcile_failed_pending_reason_for_key(key);
        self.pending_reason_drafts
            .borrow()
            .get(key)
            .cloned()
            .unwrap_or_default()
    }

    pub fn set_pending_reason_draft_for(&self, key: PendingTarget, text: String) {
        let shared_key = key.to_shared_interaction_key();
        if text.is_empty() {
            self.pending_reason_drafts.borrow_mut().remove(&key);
            // N05: when the user explicitly clears the draft after failure/unlock (not `InFlight`),
            // drop any stale backup so subsequent reads never resurrect the cleared note.
            let is_in_flight = self
                .store_weak
                .borrow()
                .as_ref()
                .and_then(Weak::upgrade)
                .is_some_and(|ui| ui.is_interaction_submitting(&shared_key));
            if !is_in_flight {
                let _ = self.remove_pending_reason_backup(&shared_key);
            }
        } else {
            // N05: once the user actively types a newer rejection note, discard any older
            // submitted backup for this interaction so auto-restore never overwrites new edits.
            let _ = self.remove_pending_reason_backup(&shared_key);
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

    /// Saves a submitted rejection reason backup until confirmed resolution, snapshot settlement,
    /// or failure recovery (`N05`, `D08`), bounded to [`MAX_SUBMITTED_PENDING_REASON_BACKUPS`].
    pub fn backup_submitted_pending_reason(
        &self,
        key: &PendingTarget,
        attempt_token: Option<u64>,
        trimmed_note: String,
    ) {
        if trimmed_note.trim().is_empty() {
            return;
        }
        let shared_key = key.to_shared_interaction_key();
        let is_new_key = !self
            .submitted_pending_reason_backups
            .borrow()
            .contains_key(&shared_key);
        if is_new_key
            && self.submitted_pending_reason_backups.borrow().len()
                >= MAX_SUBMITTED_PENDING_REASON_BACKUPS
        {
            // D08: first reclaim any inactive/settled entries before falling back to oldest-first.
            if let Some(ui) = self.store_weak.borrow().as_ref().and_then(Weak::upgrade) {
                let inactive_keys: Vec<SharedInteractionKey> = {
                    let live_requests = collect_pending_requests(&ui.model.borrow());
                    let backups = self.submitted_pending_reason_backups.borrow();
                    backups
                        .iter()
                        .filter_map(|(k, (target, _, _))| {
                            let state = ui.interaction_submission_state(k);
                            let live = live_requests.iter().any(|r| {
                                r.key == *target && r.kind == PendingInteractionKind::Approval
                            });
                            (state.is_none() && !live).then(|| k.clone())
                        })
                        .collect()
                };
                for stale_key in inactive_keys {
                    let _ = self.remove_pending_reason_backup(&stale_key);
                }
            }
            while self.submitted_pending_reason_backups.borrow().len()
                >= MAX_SUBMITTED_PENDING_REASON_BACKUPS
            {
                let oldest = self
                    .submitted_pending_reason_backup_order
                    .borrow_mut()
                    .pop_front();
                if let Some(evict_key) = oldest {
                    self.submitted_pending_reason_backups
                        .borrow_mut()
                        .remove(&evict_key);
                } else {
                    let fallback = self
                        .submitted_pending_reason_backups
                        .borrow()
                        .keys()
                        .next()
                        .cloned();
                    if let Some(evict_key) = fallback {
                        self.submitted_pending_reason_backups
                            .borrow_mut()
                            .remove(&evict_key);
                    } else {
                        break;
                    }
                }
            }
        }
        self.submitted_pending_reason_backups.borrow_mut().insert(
            shared_key.clone(),
            (key.clone(), attempt_token, trimmed_note),
        );
        let mut order = self.submitted_pending_reason_backup_order.borrow_mut();
        order.retain(|k| k != &shared_key);
        order.push_back(shared_key);
    }

    /// Restores backed-up rejection notes for any interaction whose shared submission state has
    /// transitioned to `SharedSubmissionState::Failed(_)` while the current draft is empty, and
    /// permanently reclaims backups whose lock is `None` and whose approval has disappeared from
    /// the authoritative model (`N05`, `D08`). Never overwrites newer non-empty user edits.
    pub fn restore_failed_pending_reason_backups(&self, ui: &UiStore) -> usize {
        self.restore_failed_pending_reason_backups_inner(ui, true)
    }

    /// Non-signaling variant used inside render/pre-submit paths so restoring a failed note never
    /// writes reactive signals during a view render pass (`N05`).
    pub fn restore_failed_pending_reason_backups_silent(&self, ui: &UiStore) -> usize {
        self.restore_failed_pending_reason_backups_inner(ui, false)
    }

    fn restore_failed_pending_reason_backups_inner(&self, ui: &UiStore, bump: bool) -> usize {
        let (failed_keys, resolved_drop_keys): (
            Vec<SharedInteractionKey>,
            Vec<SharedInteractionKey>,
        ) = {
            let backups = self.submitted_pending_reason_backups.borrow();
            if backups.is_empty() {
                return 0;
            }
            let mut failed = Vec::new();
            let mut maybe_resolved = Vec::new();
            for (k, (target, _, _)) in backups.iter() {
                match ui.interaction_submission_state(k) {
                    Some(SharedSubmissionState::Failed(_)) => failed.push(k.clone()),
                    None => maybe_resolved.push((k.clone(), target.clone())),
                    Some(SharedSubmissionState::InFlight) => {}
                }
            }
            let mut drop_resolved = Vec::new();
            if !maybe_resolved.is_empty() {
                let live_requests = collect_pending_requests(&ui.model.borrow());
                for (k, target) in maybe_resolved {
                    let is_live = !target.host.is_empty()
                        && !target.workspace.is_empty()
                        && !target.thread.is_empty()
                        && !target.interaction.is_empty()
                        && live_requests
                            .iter()
                            .any(|r| r.key == target && r.kind == PendingInteractionKind::Approval);
                    if !is_live {
                        drop_resolved.push(k);
                    }
                }
            }
            (failed, drop_resolved)
        };
        for resolved_key in resolved_drop_keys {
            let _ = self.remove_pending_reason_backup(&resolved_key);
        }
        if failed_keys.is_empty() {
            return 0;
        }
        let mut restored = 0usize;
        for shared_key in failed_keys {
            let Some((target, _token, note)) = self.remove_pending_reason_backup(&shared_key)
            else {
                continue;
            };
            let mut drafts = self.pending_reason_drafts.borrow_mut();
            let user_has_newer_edit = drafts
                .get(&target)
                .is_some_and(|existing| !existing.trim().is_empty());
            if !user_has_newer_edit && !note.trim().is_empty() {
                drafts.insert(target, note);
                restored += 1;
            }
        }
        if bump && restored > 0 {
            self.bump_local();
        }
        restored
    }

    /// Collects the set of distinct non-empty remote `shared_workspace_id` values currently stored
    /// in local rejection drafts or submitted backups for `(host, thread, interaction)` (`F09`).
    pub(crate) fn stored_remote_workspaces_for(
        &self,
        host: &str,
        thread: &str,
        interaction: &str,
    ) -> BTreeSet<String> {
        let mut stored = BTreeSet::new();
        for k in self.pending_reason_drafts.borrow().keys() {
            if k.remote
                && k.host == host
                && k.thread == thread
                && k.interaction == interaction
                && !k.workspace.trim().is_empty()
            {
                stored.insert(k.workspace.clone());
            }
        }
        for k in self.submitted_pending_reason_backups.borrow().keys() {
            if k.host_id.as_deref() == Some(host)
                && k.thread_id == thread
                && k.interaction_id == interaction
                && let Some(sw) = k
                    .shared_workspace_id
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
            {
                stored.insert(sw.to_owned());
            }
        }
        stored
    }

    /// Permanently clears both rejection reason drafts and submitted backups once Core confirms
    /// `InteractionResolved` or `RemoteInteractionResolved` (`N05`, `D09`, `F09`).
    ///
    /// For remote interactions, enforces exact `shared_workspace_id` isolation whenever provided
    /// (`Some(sw)`). When the event omits `shared_workspace_id` (`None`), consults the
    /// authoritative model so colliding `(host_id, thread_id, interaction_id)` entries in ANOTHER
    /// shared workspace that are still live in `pending_interactions` are NEVER mistakenly cleared.
    /// Furthermore, if the reducer already cleared `host_state.pending_interactions` for `thread`
    /// (`live_remote_workspaces` empty) while >= 2 distinct local workspaces exist for that same
    /// `(host, thread, interaction)` and no active remote view disambiguates them, conservatively
    /// preserves all entries rather than blindly deleting both workspaces (`F09`).
    pub fn clear_pending_reason_and_backup_for(
        &self,
        remote: bool,
        host: &str,
        shared_workspace_id: Option<&str>,
        thread: &str,
        interaction: &str,
    ) {
        let explicit_sw = shared_workspace_id.map(str::trim).filter(|s| !s.is_empty());

        let stored_remote_ws: BTreeSet<String> = if remote && explicit_sw.is_none() {
            self.stored_remote_workspaces_for(host, thread, interaction)
        } else {
            BTreeSet::new()
        };

        let (resolved_unique_sw, active_resolved_sw, live_remote_workspaces): (
            Option<String>,
            Option<String>,
            BTreeSet<String>,
        ) = if remote && explicit_sw.is_none() {
            if let Some(ui) = self.store_weak.borrow().as_ref().and_then(Weak::upgrade) {
                let model = ui.model.borrow();
                let live_ws: BTreeSet<String> = collect_pending_requests(&model)
                    .into_iter()
                    .filter(|r| {
                        r.key.remote
                            && r.key.host == host
                            && r.key.thread == thread
                            && r.key.interaction == interaction
                    })
                    .map(|r| r.key.workspace)
                    .collect();
                let active_sw = model
                    .active_remote_thread
                    .as_ref()
                    .filter(|active| {
                        active.host_id == host
                            && active.summary.thread_id == thread
                            && !active.shared_workspace_id.is_empty()
                            && !live_ws.contains(&active.shared_workspace_id)
                    })
                    .map(|active| active.shared_workspace_id.clone());
                let mut known_thread_ws: BTreeSet<String> = BTreeSet::new();
                if let Some(ref sw) = active_sw {
                    known_thread_ws.insert(sw.clone());
                }
                if let Some(host_state) = model.remote_host_states.get(host) {
                    for p in &host_state.pending_interactions {
                        if p.thread_id == thread && !p.shared_workspace_id.is_empty() {
                            known_thread_ws.insert(p.shared_workspace_id.clone());
                        }
                    }
                }
                let unique = (known_thread_ws.len() == 1)
                    .then(|| known_thread_ws.into_iter().next())
                    .flatten()
                    .filter(|sw| !live_ws.contains(sw));
                (unique, active_sw, live_ws)
            } else {
                (None, None, BTreeSet::new())
            }
        } else {
            (None, None, BTreeSet::new())
        };

        // F09: when `shared_workspace_id` was omitted and `live_remote_workspaces` is empty (e.g.
        // reducer already cleared `host_state.pending_interactions` by `thread_id`), distinguish:
        // - 1 stored workspace -> safe unique clear;
        // - >= 2 stored workspaces -> clear ONLY active remote view's `sw` if viewing one, else
        //   conservatively preserve both rather than blindly wiping colliding workspaces!
        let f09_disambiguated_sw: Option<String> =
            if remote && explicit_sw.is_none() && live_remote_workspaces.is_empty() {
                if stored_remote_ws.len() == 1 {
                    stored_remote_ws.iter().next().cloned()
                } else if stored_remote_ws.len() >= 2 {
                    if let Some(active_sw) =
                        active_resolved_sw.filter(|sw| stored_remote_ws.contains(sw))
                    {
                        Some(active_sw)
                    } else {
                        return;
                    }
                } else {
                    None
                }
            } else {
                None
            };

        let target_sw = explicit_sw
            .or(f09_disambiguated_sw.as_deref())
            .or(resolved_unique_sw.as_deref());
        let workspace_should_clear = |entry_ws: Option<&str>| -> bool {
            if !remote {
                return true;
            }
            if let Some(sw) = target_sw {
                return entry_ws == Some(sw);
            }
            // No unique workspace could be resolved: strictly preserve every workspace whose
            // matching `(host, ws, thread, interaction)` is still live in `pending_interactions`.
            match entry_ws {
                Some(ws) => !live_remote_workspaces.contains(ws),
                None => live_remote_workspaces.is_empty(),
            }
        };

        self.pending_reason_drafts.borrow_mut().retain(|k, _| {
            !(k.remote == remote
                && k.thread == thread
                && k.interaction == interaction
                && (!remote
                    || (k.host == host && workspace_should_clear(Some(k.workspace.as_str())))))
        });
        let mut removed_backup_keys: Vec<SharedInteractionKey> = Vec::new();
        self.submitted_pending_reason_backups
            .borrow_mut()
            .retain(|k, _| {
                let drop_this = k.host_id.is_some() == remote
                    && k.thread_id == thread
                    && k.interaction_id == interaction
                    && (!remote
                        || (k.host_id.as_deref() == Some(host)
                            && workspace_should_clear(k.shared_workspace_id.as_deref())));
                if drop_this {
                    removed_backup_keys.push(k.clone());
                }
                !drop_this
            });
        if !removed_backup_keys.is_empty() {
            self.submitted_pending_reason_backup_order
                .borrow_mut()
                .retain(|k| !removed_backup_keys.contains(k));
        }
    }

    /// Consumes a Watch / cross-domain 4-tuple approval target (`P1-06`, `N04`):
    /// - If found in live pending requests, forces `pending_compare.primary` to that exact target
    ///   (never shadowed by a previously selected primary!) and opens `Review(Pending)`.
    /// - If already resolved or missing, clears any stale `pending_compare.primary` (never
    ///   auto-falling back to another item `X` while preserving `X`'s rejection draft!), removes
    ///   any matching expired `pinned_compare`, shows an explicit warning Toast, and opens
    ///   `Review(Pending)`.
    pub fn inspect_approval_by_quad(
        &self,
        cx: &FeatureCtx,
        payload: InspectApprovalPayload,
    ) -> bool {
        self.remember_review_sub(ReviewSubTab::Pending);
        let found = {
            let model = cx.store.model.borrow();
            find_pending_request_by_quad(&model, &payload)
        };
        let target_route = RightPanelRoute::Review(ReviewSubTab::Pending);
        let need_open_route = !cx.store.signals.right_panel_open.get_untracked()
            || cx.store.signals.right_panel_route.get_untracked() != target_route;
        if let Some(req) = found {
            self.select_pending_request(req);
            if need_open_route {
                cx.dispatch(UiIntent::OpenRightRoute(target_route));
            }
            true
        } else {
            {
                let mut cmp = self.pending_compare.borrow_mut();
                cmp.primary = None;
                let pin_matches_expired = cmp.pinned_compare.as_ref().is_some_and(|p| {
                    p.key.thread == payload.thread_id
                        && p.key.interaction == payload.interaction_id
                        && payload.host_id.as_deref().is_none_or(|h| {
                            (p.key.remote && p.key.host == h) || (!p.key.remote && h == "local")
                        })
                });
                if pin_matches_expired {
                    cmp.pinned_compare = None;
                }
            }
            *self.pending_expanded_reason.borrow_mut() = None;
            self.bump_local();
            show_workspace_toast(&cx.store, ToastTone::Warning, "该审批已处理或已失效");
            if need_open_route {
                cx.dispatch(UiIntent::OpenRightRoute(target_route));
            }
            false
        }
    }

    // ---- Confirmed Diff, Remote Changes & Worktree Git ----

    pub fn mark_changes_read_if_unseen(&self, thread_id: &str) -> bool {
        self.marked_changes_read_threads
            .borrow_mut()
            .insert(thread_id.to_owned())
    }

    /// Executes the foreground `MarkChangesRead` gate outside render closures (`P2-05`, `P2-10`):
    /// performs strictly read-only precondition checks and dispatches `UiCommand::MarkChangesRead`
    /// so `bridge/dispatch.rs` remains the single writer for optimistic read-state & signals.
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
            let model = cx.store.model.borrow();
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
            tid
        };
        cx.dispatch(UiIntent::DispatchCore(Box::new(
            UiCommand::MarkChangesRead {
                thread_id: tid.clone(),
            },
        )));
        // N10: if `bridge/dispatch.rs` immediately rolled `has_unread_changes` back to `true` on
        // synchronous disconnect, drop the local dedup marker so reconnecting and re-entering the
        // same Diff view submits `MarkChangesRead` without waiting for a new `TurnChangesUpdated`.
        let still_unread = cx
            .store
            .model
            .borrow()
            .threads
            .iter()
            .find(|t| t.id == tid)
            .is_some_and(|t| t.has_unread_changes);
        if still_unread {
            self.marked_changes_read_threads.borrow_mut().remove(&tid);
        }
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
        let (started_draft_version, authoritative_root, check_inputs) = {
            let model = cx.store.model.borrow();
            let draft = model.draft_payload_for(Some(&tid));
            let auth_root = resolve_authoritative_worktree_root_from_model(&model, &tid);
            let inputs: Vec<DiffAnnotationCheckInput> = draft
                .annotations
                .iter()
                .filter_map(|ann| {
                    let anchor = DiffAnchor::decode(ann)?;
                    if anchor.thread != tid {
                        return None;
                    }
                    Some(DiffAnnotationCheckInput::from_annotation(ann, anchor))
                })
                .collect();
            (draft.version, auth_root, inputs)
        };
        *self.git_refreshing_scope.borrow_mut() = Some(scope.clone());

        if nsh_core::element::try_os().is_some() {
            let ctl = controller_for_store(&cx.store);
            let cx_bg = cx.clone();
            let row_bg = effective_row.clone();
            let dir_bg = dir.clone();
            let verifier = self.preflight.verifier();
            self.spawn_on_stable_owner(&cx.store, async move {
                let mut guard = GitRefreshGuard::new(Rc::clone(&ctl), req_gen);
                let res = blocking(move || {
                    let snap_res = git_snapshot(&dir_bg, row_bg.as_ref());
                    let checks: Vec<(DiffAnnotationCheckInput, DiffAnchorCheckResult)> =
                        check_inputs
                            .into_iter()
                            .map(|input| {
                                let check = verify_anchor_for_git_refresh_blocking(
                                    verifier.as_ref(),
                                    &input.anchor,
                                    authoritative_root.as_deref(),
                                );
                                (input, check)
                            })
                            .collect();
                    (snap_res, checks)
                })
                .await;
                guard.disarm();
                if ctl.git_request_gen.get() == req_gen {
                    *ctl.git_refreshing_scope.borrow_mut() = None;
                }
                match res {
                    Ok((snap_res, checks)) => {
                        if ctl.git_request_gen.get() != req_gen
                            || ctl.current_git_scope(&cx_bg.store).as_ref() != Some(&scope)
                        {
                            ctl.bump_local();
                            return;
                        }
                        *ctl.git_snapshot_scope.borrow_mut() = Some(scope);
                        *ctl.git_snapshot.borrow_mut() = Some(snap_res);
                        ctl.preflight.bump_git_epoch();
                        ctl.apply_diff_annotation_checks(
                            &cx_bg,
                            &tid,
                            started_draft_version,
                            checks,
                        );
                        ctl.bump_local();
                    }
                    Err(_) => {
                        // P1-08: ensure blocking failure releases refreshing state and surfaces
                        // a recoverable state rather than getting stuck.
                        if ctl.git_request_gen.get() == req_gen
                            && ctl.current_git_scope(&cx_bg.store).as_ref() == Some(&scope)
                        {
                            *ctl.git_snapshot_scope.borrow_mut() = Some(scope);
                            *ctl.git_snapshot.borrow_mut() =
                                Some(Err("工作区 Git 刷新后台任务异常中断，请重试".to_owned()));
                        }
                        ctl.bump_local();
                    }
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
            let verifier = self.preflight.verifier();
            let checks: Vec<(DiffAnnotationCheckInput, DiffAnchorCheckResult)> = check_inputs
                .into_iter()
                .map(|input| {
                    let check = verify_anchor_for_git_refresh_blocking(
                        verifier.as_ref(),
                        &input.anchor,
                        authoritative_root.as_deref(),
                    );
                    (input, check)
                })
                .collect();
            let _ = self.apply_diff_annotation_checks(cx, &tid, started_draft_version, checks);
            self.bump_local();
        }
    }

    /// Reconciles completed Diff annotation checks strictly against the CURRENT live draft
    /// (`P1-09`):
    /// - Missing `ann.id` (deleted or cleared on enqueue) -> strictly dropped, NEVER resurrected;
    /// - Modified anchor/quote/span (rebound by user) -> strictly dropped, NEVER overwritten;
    /// - Still present with identical anchor (even if note was edited while checking) -> bases
    ///   the stale-latch update on the LIVE `live_ann` (preserving latest note) and carries
    ///   `expected_version: Some(live_draft.version)`.
    pub(crate) fn apply_diff_annotation_checks(
        &self,
        cx: &FeatureCtx,
        tid: &str,
        _started_draft_version: u64,
        checks: Vec<(DiffAnnotationCheckInput, DiffAnchorCheckResult)>,
    ) -> usize {
        let mut stale_count = 0usize;
        for (input, check) in checks {
            let live_match = {
                let model = cx.store.model.borrow();
                let live_draft = model.draft_payload_for(Some(tid));
                live_draft
                    .annotations
                    .iter()
                    .find(|ann| ann.id == input.ann_id)
                    .and_then(|live_ann| {
                        let live_anchor = DiffAnchor::decode(live_ann)?;
                        input
                            .matches_live_anchor(live_ann, &live_anchor)
                            .then(|| (live_draft.version, live_ann.clone(), live_anchor))
                    })
            };

            let Some((live_version, mut live_ann, mut live_anchor)) = live_match else {
                // Annotation was deleted, cleared on enqueue, or rebound to a different anchor —
                // strictly discard the stale background writeback!
                self.preflight.clear_annotation_state(tid, &input.ann_id);
                continue;
            };

            match check {
                DiffAnchorCheckResult::Matched => {
                    if !live_anchor.stale {
                        self.preflight.clear_annotation_state(tid, &live_ann.id);
                    }
                }
                DiffAnchorCheckResult::Stale { current } => {
                    stale_count += 1;
                    self.preflight
                        .record_observed_stale(tid, &live_ann.id, current);
                    if !live_anchor.stale {
                        live_anchor.mark_stale(&mut live_ann);
                        cx.dispatch(UiIntent::MutateDraft {
                            target_owner: Some(tid.to_owned()),
                            expected_version: Some(live_version),
                            mutation: DraftMutation::UpsertAnnotation(live_ann),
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
    /// rebind candidates (`P1-3`, `P1-09`, `P2-4`, `N07`).
    ///
    /// Strictly enforces authoritative root containment before invoking `verifier` so anchors
    /// pointing at a pre-migration directory NEVER run Git commands against the old repo (`N07`).
    pub fn recheck_diff_annotations_with(
        &self,
        cx: &FeatureCtx,
        verifier: &dyn DiffAnchorVerifier,
    ) -> usize {
        let (tid, started_draft_version, authoritative_root, inputs) = {
            let model = cx.store.model.borrow();
            if model.is_remote_composer_target() || is_archived_view_active(&model) {
                return 0;
            }
            let Some(tid) = model.active_thread_id.clone() else {
                return 0;
            };
            let auth_root = resolve_authoritative_worktree_root_from_model(&model, &tid);
            let draft = model.draft_payload_for(Some(&tid));
            let inputs: Vec<DiffAnnotationCheckInput> = draft
                .annotations
                .iter()
                .filter_map(|ann| {
                    let anchor = DiffAnchor::decode(ann)?;
                    if anchor.thread != tid {
                        return None;
                    }
                    Some(DiffAnnotationCheckInput::from_annotation(ann, anchor))
                })
                .collect();
            (tid, draft.version, auth_root, inputs)
        };
        let checks: Vec<_> = inputs
            .into_iter()
            .map(|input| {
                let check = verify_anchor_for_git_refresh_lexical(
                    verifier,
                    &input.anchor,
                    authoritative_root.as_deref(),
                );
                (input, check)
            })
            .collect();
        let stale_count =
            self.apply_diff_annotation_checks(cx, &tid, started_draft_version, checks);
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

    pub fn begin_library_history_load_for(
        &self,
        target: LibraryTargetKey,
        before_seq: i64,
        generation: u64,
    ) -> bool {
        let mut slot = self.library_history_loading.borrow_mut();
        if slot.is_some() {
            return false;
        }
        *slot = Some(LibraryHistoryLoadingState {
            target,
            before_seq,
            generation,
        });
        drop(slot);
        self.bump_local();
        true
    }

    pub fn bind_library_history_loading_generation(
        &self,
        target: &LibraryTargetKey,
        before_seq: i64,
        generation: u64,
    ) {
        if let Some(ref mut st) = *self.library_history_loading.borrow_mut()
            && &st.target == target
            && st.before_seq == before_seq
        {
            st.generation = generation;
        }
    }

    pub fn clear_library_history_loading(&self) {
        if self.library_history_loading.borrow_mut().take().is_some() {
            self.bump_local();
        }
    }

    pub fn is_library_history_loading(&self) -> bool {
        self.library_history_loading.borrow().is_some()
    }

    pub fn is_library_history_loading_for(&self, target: &LibraryTargetKey) -> bool {
        self.library_history_loading
            .borrow()
            .as_ref()
            .is_some_and(|st| &st.target == target)
    }

    pub fn ingest_inspector_page_for(&self, target: LibraryTargetKey, page: TranscriptPage) {
        if target.is_remote {
            return;
        }
        {
            let mut loading = self.library_history_loading.borrow_mut();
            if loading.as_ref().is_some_and(|st| st.target == target) {
                *loading = None;
            }
        }
        let mut map = self.inspector_pages.borrow_mut();
        let pages = map.entry(target).or_default();
        if let Some(existing) = pages
            .iter_mut()
            .find(|p| p.thread_id == page.thread_id && p.earliest_seq == page.earliest_seq)
        {
            *existing = page;
        } else {
            pages.push(page);
            pages.sort_by_key(|p| p.earliest_seq.unwrap_or(i64::MAX));
        }
        drop(map);
        self.bump_local();
    }

    /// Consumes a routed `PageConsumer::LibraryInspector` page strictly when the matching
    /// `library_history_loading` state is still active, matches `page.thread_id` (and optional
    /// `landed_generation`), AND its dispatched `LibraryTargetKey` still equals the thread's
    /// current authoritative workspace root (`N08`). Late pages arriving after a target switch or
    /// local worktree/root migration are strictly dropped and NEVER cached under the new root!
    pub(crate) fn consume_pending_library_inspector_page(
        &self,
        ui: &UiStore,
        landed_generation: Option<u64>,
    ) -> bool {
        let Some(page) = ui.transient.borrow_mut().library_inspector_page.take() else {
            return false;
        };
        let Some(st) = self.library_history_loading.borrow().clone() else {
            // Loading was cleared on target switch / root migration / cancellation -> drop late page.
            return false;
        };
        if st.target.is_remote || st.target.thread_id != page.thread_id {
            return false;
        }
        if let Some(gen_id) = landed_generation
            && st.generation > 0
            && st.generation != gen_id
        {
            // C02: if the dropped page belonged to this thread with a mismatched generation and
            // `PageCoordinatorState` no longer holds any active/pending/queued `LibraryInspector`
            // request for `st.generation`, immediately release the single-flight loading lock so
            // the user can retry without getting stuck.
            let still_active_for_st = {
                let coord = ui.page_coordinator.borrow();
                coord_has_inspector_older_generation(&coord, &st.target.thread_id, st.generation)
            };
            if !still_active_for_st {
                self.clear_library_history_loading();
            }
            return false;
        }
        let authoritative_target =
            local_library_target_key_for_thread(&ui.model.borrow(), &page.thread_id);
        if st.target != authoritative_target {
            // Same local thread migrated to a different workspace/worktree root while page was
            // in flight -> clear obsolete loading and drop late page strictly!
            self.clear_library_history_loading();
            return false;
        }
        self.ingest_inspector_page_for(st.target, page);
        true
    }

    pub fn inspector_pages_for(&self, target: &LibraryTargetKey) -> Vec<TranscriptPage> {
        if target.is_remote {
            return Vec::new();
        }
        self.inspector_pages
            .borrow()
            .get(target)
            .cloned()
            .unwrap_or_default()
    }

    pub fn inspector_pages_snapshot(&self) -> Vec<TranscriptPage> {
        self.inspector_pages
            .borrow()
            .iter()
            .filter(|(k, _)| !k.is_remote)
            .flat_map(|(_, pages)| pages.iter().cloned())
            .collect()
    }

    pub fn earliest_inspector_seq_for(&self, target: &LibraryTargetKey) -> Option<i64> {
        if target.is_remote {
            return None;
        }
        self.inspector_pages
            .borrow()
            .get(target)?
            .iter()
            .filter(|p| p.thread_id == target.thread_id)
            .filter_map(|p| p.earliest_seq)
            .min()
    }

    pub fn earliest_inspector_seq(&self, thread_id: &str) -> Option<i64> {
        self.inspector_pages
            .borrow()
            .iter()
            .filter(|(k, _)| !k.is_remote && k.thread_id == thread_id)
            .flat_map(|(_, pages)| pages.iter())
            .filter_map(|p| p.earliest_seq)
            .min()
    }

    /// Validates HTML preview input syntax on the UI thread (zero filesystem I/O, `P2-07`), then
    /// runs canonicalization, trusted-root boundary checks, fingerprint lookup, bounded skeleton
    /// parsing, and PNG snapshot capture asynchronously off the UI thread under the stable Owner
    /// (`P1-08`, `P1-10`).
    pub fn open_html_detail(
        &self,
        cx: &FeatureCtx,
        key: String,
        display_name: String,
        workspace_root: Option<String>,
        display_path: String,
        resolved_path: Option<PathBuf>,
    ) -> bool {
        let active_target = active_library_target_key(&cx.store.model.borrow());
        if active_target.as_ref().is_some_and(|t| t.is_remote) {
            show_workspace_toast(
                &cx.store,
                ToastTone::Info,
                "远端会话暂不支持本地 HTML 快照预览",
            );
            return false;
        }
        if let Err(err) = precheck_html_preview_input_syntax(
            workspace_root.as_deref(),
            &display_path,
            resolved_path.as_deref(),
        ) {
            show_workspace_toast(&cx.store, ToastTone::Error, err);
            return false;
        }

        let next_gen = self.html_detail_gen.get().saturating_add(1);
        self.html_detail_gen.set(next_gen);

        if nsh_core::element::try_os().is_some() {
            *self.html_detail_target_scope.borrow_mut() = active_target.clone();
            *self.html_detail_state.borrow_mut() = Some(HtmlDetailState {
                key,
                display_name: display_name.clone(),
                workspace_root: workspace_root.clone(),
                display_path: display_path.clone(),
                raw_resolved_path: resolved_path.clone(),
                resolved_path: None,
                loading: true,
                skeleton: None,
                snapshot_path: None,
                error: None,
                generation: next_gen,
            });
            self.bump_local();
            self.launch_html_detail_load(
                cx,
                active_target,
                workspace_root,
                display_path,
                resolved_path,
                display_name,
                next_gen,
                true,
            );
            true
        } else {
            // Headless synchronous test path (no NSH OS runtime).
            let (canon, fp) = match resolve_html_preview_with_fingerprint_blocking(
                workspace_root.as_deref(),
                &display_path,
                resolved_path.as_deref(),
            ) {
                Ok(pair) => pair,
                Err(err) => {
                    show_workspace_toast(&cx.store, ToastTone::Error, err);
                    return false;
                }
            };
            let cached_snap = fp.and_then(|(ms, mn, len)| {
                self.html_snapshot_cache
                    .borrow()
                    .get(&(canon.clone(), ms, mn, len))
                    .cloned()
            });
            let skel = read_html_skeleton_bounded(&canon, &display_name);
            let (snap_opt, err_opt) = match cached_snap {
                Some(p) => (Some(p), None),
                None => (
                    None,
                    Some("当前环境未运行无头快照进程，已展示有界 HTML 结构骨架".to_owned()),
                ),
            };
            *self.html_detail_target_scope.borrow_mut() = active_target;
            *self.html_detail_state.borrow_mut() = Some(HtmlDetailState {
                key,
                display_name,
                workspace_root,
                display_path,
                raw_resolved_path: resolved_path,
                resolved_path: Some(canon),
                loading: false,
                skeleton: skel,
                snapshot_path: snap_opt,
                error: err_opt,
                generation: next_gen,
            });
            self.bump_local();
            true
        }
    }

    pub fn retry_html_snapshot(&self, cx: &FeatureCtx) {
        let Some(state) = self.html_detail_state.borrow().clone() else {
            return;
        };
        let active_target = active_library_target_key(&cx.store.model.borrow());
        if active_target.as_ref().is_some_and(|t| t.is_remote) {
            self.close_html_detail();
            return;
        }
        let next_gen = self.html_detail_gen.get().saturating_add(1);
        self.html_detail_gen.set(next_gen);
        *self.html_detail_target_scope.borrow_mut() = active_target.clone();
        *self.html_detail_state.borrow_mut() = Some(HtmlDetailState {
            loading: true,
            error: None,
            generation: next_gen,
            ..state.clone()
        });
        self.bump_local();
        self.launch_html_detail_load(
            cx,
            active_target,
            state.workspace_root,
            state.display_path,
            state.raw_resolved_path.or(state.resolved_path),
            state.display_name,
            next_gen,
            false,
        );
    }

    #[allow(clippy::too_many_arguments)]
    fn launch_html_detail_load(
        &self,
        cx: &FeatureCtx,
        expected_target: Option<LibraryTargetKey>,
        workspace_root: Option<String>,
        display_path: String,
        raw_resolved_path: Option<PathBuf>,
        display_name: String,
        detail_gen: u64,
        allow_memory_cache: bool,
    ) {
        if nsh_core::element::try_os().is_some() {
            let ctl = controller_for_store(&cx.store);
            let cx_bg = cx.clone();
            let cache_snapshot = if allow_memory_cache {
                self.html_snapshot_cache.borrow().clone()
            } else {
                BTreeMap::new()
            };
            self.spawn_on_stable_owner(&cx.store, async move {
                let mut guard = HtmlDetailLoadGuard::new(Rc::clone(&ctl), detail_gen);
                let res = blocking(move || {
                    let (canon, fp) = resolve_html_preview_with_fingerprint_blocking(
                        workspace_root.as_deref(),
                        &display_path,
                        raw_resolved_path.as_deref(),
                    )?;
                    let skel = read_html_skeleton_bounded(&canon, &display_name);
                    let cached_snap = fp.and_then(|(ms, mn, len)| {
                        cache_snapshot.get(&(canon.clone(), ms, mn, len)).cloned()
                    });
                    let snap_res = match cached_snap {
                        Some(p) => Ok(p),
                        None => load_or_capture_html_snapshot_blocking(&canon),
                    };
                    Ok::<_, String>((canon, skel, snap_res, fp))
                })
                .await;
                guard.disarm();
                if ctl.html_detail_gen.get() != detail_gen {
                    return;
                }
                let live_target = active_library_target_key(&cx_bg.store.model.borrow());
                if live_target != expected_target
                    || *ctl.html_detail_target_scope.borrow() != expected_target
                {
                    return;
                }
                match res {
                    Ok(Ok((canon_done, skel, snap_res, fp))) => {
                        let (snap_opt, err_opt) = match snap_res {
                            Ok(png_path) => {
                                if let Some((ms, mn, len)) = fp {
                                    ctl.html_snapshot_cache.borrow_mut().insert(
                                        (canon_done.clone(), ms, mn, len),
                                        png_path.clone(),
                                    );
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
                            st.resolved_path = Some(canon_done);
                            st.loading = false;
                            st.skeleton = skel;
                            st.snapshot_path = snap_opt;
                            st.error = err_opt;
                        }
                        ctl.bump_local();
                    }
                    Ok(Err(validation_err)) => {
                        *ctl.html_detail_state.borrow_mut() = None;
                        *ctl.html_detail_target_scope.borrow_mut() = None;
                        show_workspace_toast(&cx_bg.store, ToastTone::Error, validation_err);
                        ctl.bump_local();
                    }
                    Err(_) => {
                        if let Some(ref mut st) = *ctl.html_detail_state.borrow_mut()
                            && st.generation == detail_gen
                        {
                            st.loading = false;
                            st.error = Some("后台 HTML 预览任务异常中断，请点击重试".to_owned());
                        }
                        ctl.bump_local();
                    }
                }
            });
        } else {
            let res = resolve_html_preview_with_fingerprint_blocking(
                workspace_root.as_deref(),
                &display_path,
                raw_resolved_path.as_deref(),
            );
            match res {
                Ok((canon, fp)) => {
                    let cached_snap = if allow_memory_cache {
                        fp.and_then(|(ms, mn, len)| {
                            self.html_snapshot_cache
                                .borrow()
                                .get(&(canon.clone(), ms, mn, len))
                                .cloned()
                        })
                    } else {
                        None
                    };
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
                        st.resolved_path = Some(canon);
                        st.loading = false;
                        st.skeleton = skel;
                        st.snapshot_path = snap_opt;
                        st.error = err_opt;
                    }
                    self.bump_local();
                }
                Err(err) => {
                    *self.html_detail_state.borrow_mut() = None;
                    *self.html_detail_target_scope.borrow_mut() = None;
                    show_workspace_toast(&cx.store, ToastTone::Error, err);
                    self.bump_local();
                }
            }
        }
    }

    pub fn close_html_detail(&self) {
        self.html_detail_gen
            .set(self.html_detail_gen.get().saturating_add(1));
        *self.html_detail_target_scope.borrow_mut() = None;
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

/// Executes any workspace command action (used by `PaletteCommandRegistry::register_with_handler`
/// and `IntentHandlerRegistry` for `workspace-211:*`, `workspace/*`, and `palette/*`, `P1-12`).
pub fn execute_workspace_command(
    cx: &FeatureCtx,
    ctl: &WorkspaceController,
    action: &str,
    payload: Option<String>,
) -> bool {
    let normalized = action.strip_prefix("workspace-211:").unwrap_or(action);
    match normalized {
        "open_review_pending" => {
            ctl.remember_review_sub(ReviewSubTab::Pending);
            cx.dispatch(UiIntent::OpenRightRoute(RightPanelRoute::Review(
                ReviewSubTab::Pending,
            )));
            true
        }
        "open_review_diff" => {
            ctl.remember_review_sub(ReviewSubTab::Diff);
            ctl.diff_section_mode.set(DiffSectionMode::ConfirmedChanges);
            cx.dispatch(UiIntent::OpenRightRoute(RightPanelRoute::Review(
                ReviewSubTab::Diff,
            )));
            true
        }
        "open_review_git" => {
            ctl.remember_review_sub(ReviewSubTab::Diff);
            ctl.set_diff_section_mode(DiffSectionMode::WorktreeGit, cx);
            cx.dispatch(UiIntent::OpenRightRoute(RightPanelRoute::Review(
                ReviewSubTab::Diff,
            )));
            true
        }
        "open_files_library" => {
            ctl.remember_files_sub(FilesSubTab::Library);
            cx.dispatch(UiIntent::OpenRightRoute(RightPanelRoute::Files(
                FilesSubTab::Library,
            )));
            true
        }
        "open_files_tree" => {
            ctl.remember_files_sub(FilesSubTab::WorkspaceTree);
            cx.dispatch(UiIntent::OpenRightRoute(RightPanelRoute::Files(
                FilesSubTab::WorkspaceTree,
            )));
            true
        }
        "open_session_context" => {
            ctl.remember_session_sub(SessionSubTab::Context);
            cx.dispatch(UiIntent::OpenRightRoute(RightPanelRoute::Session(
                SessionSubTab::Context,
            )));
            true
        }
        "open_session_background" => {
            ctl.remember_session_sub(SessionSubTab::Background);
            cx.dispatch(UiIntent::OpenRightRoute(RightPanelRoute::Session(
                SessionSubTab::Background,
            )));
            true
        }
        "toggle_right_panel" => {
            if cx.store.signals.right_panel_open.get_untracked() {
                cx.dispatch(UiIntent::CloseRightPanel);
            } else {
                let route = cx.store.signals.right_panel_route.get_untracked();
                cx.dispatch(UiIntent::OpenRightRoute(route));
            }
            true
        }
        "preview_artifact" | "open_file_preview" => {
            if let Some(raw_path) = payload.filter(|p| !p.trim().is_empty()) {
                ctl.remember_files_sub(FilesSubTab::WorkspaceTree);
                let remote_scope = {
                    let model = cx.store.model.borrow();
                    if model.is_remote_composer_target() {
                        model
                            .active_remote_thread
                            .as_ref()
                            .map(|r| (r.host_id.clone(), r.shared_workspace_id.clone()))
                            .or_else(|| {
                                model
                                    .remote_new_thread_draft
                                    .as_ref()
                                    .map(|d| (d.host_id.clone(), d.shared_workspace_id.clone()))
                            })
                    } else {
                        None
                    }
                };
                if let Some((host_id, sw_id)) = remote_scope {
                    ctl.open_remote_file(cx, host_id, sw_id, raw_path);
                } else {
                    ctl.open_local_file_preview(cx, raw_path);
                }
                cx.dispatch(UiIntent::OpenRightRoute(RightPanelRoute::Files(
                    FilesSubTab::WorkspaceTree,
                )));
                true
            } else {
                false
            }
        }
        "focus_change_path" => {
            *ctl.focus_change_path.borrow_mut() = payload;
            ctl.remember_review_sub(ReviewSubTab::Diff);
            ctl.diff_section_mode.set(DiffSectionMode::ConfirmedChanges);
            cx.dispatch(UiIntent::OpenRightRoute(RightPanelRoute::Review(
                ReviewSubTab::Diff,
            )));
            true
        }
        "refresh_git" => {
            ctl.refresh_git(cx, None);
            true
        }
        "clear_selected_pending" => {
            ctl.clear_selected_pending();
            true
        }
        _ => false,
    }
}

/// Verifies a Diff anchor during synchronous Git recheck strictly enforcing lexical authoritative
/// root containment before calling `verifier` (`N07`: never reads an old pre-migration repo).
pub(crate) fn verify_anchor_for_git_refresh_lexical(
    verifier: &dyn DiffAnchorVerifier,
    anchor: &DiffAnchor,
    authoritative_root: Option<&str>,
) -> DiffAnchorCheckResult {
    let Some(auth_root) = authoritative_root else {
        return DiffAnchorCheckResult::Blocked {
            reason: "当前会话未绑定有效的工作区根，已跳过旧目录 Git 读取".to_owned(),
        };
    };
    if !anchor_root_matches_authoritative_root(&anchor.root, Some(auth_root)) {
        return DiffAnchorCheckResult::Stale { current: None };
    }
    verifier.verify_anchor(anchor)
}

/// Verifies a Diff anchor during background/disk Git refresh enforcing BOTH lexical authoritative
/// root containment AND fail-closed disk `canonicalize` root validation (`N07`). Never invokes
/// `verifier` on an unverified or migrated old root directory!
pub(crate) fn verify_anchor_for_git_refresh_blocking(
    verifier: &dyn DiffAnchorVerifier,
    anchor: &DiffAnchor,
    authoritative_root: Option<&str>,
) -> DiffAnchorCheckResult {
    let Some(auth_root) = authoritative_root else {
        return DiffAnchorCheckResult::Blocked {
            reason: "当前会话未绑定有效的工作区根，已跳过旧目录 Git 读取".to_owned(),
        };
    };
    if !anchor_root_matches_authoritative_root(&anchor.root, Some(auth_root)) {
        return DiffAnchorCheckResult::Stale { current: None };
    }
    if !verify_anchor_root_disk_canonical_blocking(&anchor.root, auth_root) {
        return DiffAnchorCheckResult::Stale { current: None };
    }
    verifier.verify_anchor(anchor)
}

/// One-time root installation hook for WO-211 (`install_all` in `features/mod.rs`).
///
/// Wires:
/// 1. `ShellFocusRegion::RightPanel` real F6 focus consumer (returns `false` when unmounted);
/// 2. `PREFLIGHT_SLOT_DIFF_ANNOTATIONS` independent Diff preflight reviewer (works even when the
///    right inspector panel is closed, and never disturbs `PREFLIGHT_SLOT_MESSAGE_ANNOTATIONS`);
/// 3. `register_intent_handler("workspace-211", ...)` for workspace custom, Watch approval
///    4-tuple (`P1-06`), palette fallback (`P1-12`), & route intents;
/// 4. `register_event_observer("workspace-211", ...)` for remote workspace dir/file/changes,
///    peer revocation/removal, `LibraryInspector` isolated pages (`P2-03`), and draft invalidation;
/// 5. `palette_commands.register_with_handler` executable right-panel commands (`P1-12`).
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

    // 2a. B02 & N08: subscribe to `UiStore::page_outcomes` so undelivered/exhausted/disconnected
    //     `LibraryInspector` pages reliably clear loading and landed pages validate root + gen.
    {
        let ctl_page = Rc::clone(&ctl);
        cx.store.page_outcomes.subscribe(move |ui, notice| {
            if notice.consumer != PageConsumer::LibraryInspector {
                return;
            }
            match &notice.outcome {
                PageOutcomeKind::Failed { .. } => {
                    let should_clear = {
                        let loading = ctl_page.library_history_loading.borrow();
                        if let Some(st) = loading.as_ref() {
                            // C02 / R-213h P2-2: once both sides carry a non-zero generation,
                            // strictly match `st.generation == notice.generation` so a late `Failed`
                            // from an older generation can NEVER clear a freshly issued same-thread
                            // request's loading lock; fall back to `before_seq == cursor_seq` ONLY
                            // when generation binding has not completed (`0`).
                            let gen_matches = if st.generation > 0 && notice.generation > 0 {
                                st.generation == notice.generation
                            } else {
                                st.before_seq == notice.cursor_seq
                            };
                            let matches_this = !st.target.is_remote
                                && st.target.thread_id == notice.thread_id
                                && gen_matches;
                            let coord_has_inspector =
                                coord_has_any_inspector_work(&ui.page_coordinator.borrow());
                            matches_this || !coord_has_inspector
                        } else {
                            false
                        }
                    };
                    if should_clear {
                        ctl_page.clear_library_history_loading();
                    }
                }
                PageOutcomeKind::Landed { .. } => {
                    let _ = ctl_page
                        .consume_pending_library_inspector_page(ui, Some(notice.generation));
                }
            }
        });
    }

    // 2b. N01: subscribe to `UiStore::preflight_cancelled` so cancelled/evicted preflight requests
    //     immediately reclaim in-flight tracking, per-queue-item watermarks, and stale cache entries.
    {
        let ctl_cancel = Rc::clone(&ctl);
        cx.store
            .preflight_cancelled
            .subscribe(move |ui, request_id| {
                if ctl_cancel.preflight.on_preflight_cancelled(ui, request_id) {
                    ctl_cancel.bump_local();
                }
            });
    }

    // 2c. N05: reactively restore backed-up rejection reason drafts whenever an async approval
    //     attempt fails (backpressure exhaustion, disconnect, withdrawal, or `CoreEvent::Error`)
    //     and signals commit, without clobbering newer user edits.
    {
        let ctl_restore = Rc::clone(&ctl);
        let ui_restore = Rc::clone(&cx.store);
        cx.store.app_owner.run(move || {
            effect(move || {
                let _ = ui_restore.signals.transient_rev.get();
                let _ = ui_restore.signals.workspace_rev.get();
                let _ = ctl_restore.restore_failed_pending_reason_backups(&ui_restore);
            });
        });
    }

    // 3. Register workspace intent handler (`"workspace-211"`).
    {
        let ctl_intent = Rc::clone(&ctl);
        let cx_intent = cx.clone();
        cx.register_intent_handler("workspace-211", move |ui, intent| match intent {
            // P1-06: consume Watch / cross-domain 4-tuple approval inspection (canonical
            // `workspace / inspect_approval` JSON payload AND legacy `cards / inspect_approval`
            // pipe-delimited fallback).
            UiIntent::Custom {
                domain,
                action,
                payload,
            } if (*domain == ACTION_DOMAIN_WORKSPACE || *domain == "cards")
                && action == ACTION_INSPECT_APPROVAL =>
            {
                if let Some(raw) = payload.as_deref()
                    && let Some(decoded) = decode_inspect_approval_payload(raw)
                {
                    let _ = ctl_intent.inspect_approval_by_quad(&cx_intent, decoded);
                    true
                } else {
                    ctl_intent.clear_selected_pending();
                    show_workspace_toast(
                        &cx_intent.store,
                        ToastTone::Warning,
                        "该审批已处理或已失效",
                    );
                    true
                }
            }
            // P1-12: support `workspace-211`, `workspace`, and `palette` domain fallback for
            // `workspace-211:*` commands.
            UiIntent::Custom {
                domain,
                action,
                payload,
            } if *domain == "workspace-211"
                || *domain == ACTION_DOMAIN_WORKSPACE
                || (*domain == "palette" && action.starts_with("workspace-211:")) =>
            {
                execute_workspace_command(&cx_intent, &ctl_intent, action, payload.clone())
            }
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
            CoreEvent::InteractionResolved {
                updated_thread,
                interaction_id,
                ..
            } => {
                ctl_obs.clear_pending_reason_and_backup_for(
                    false,
                    "",
                    None,
                    &updated_thread.id,
                    interaction_id,
                );
                let mut cmp = ctl_obs.pending_compare.borrow_mut();
                let cleared_primary = cmp.primary.as_ref().is_some_and(|r| {
                    !r.key.remote
                        && r.key.thread == updated_thread.id
                        && r.key.interaction == *interaction_id
                });
                if cleared_primary {
                    cmp.primary = None;
                }
                drop(cmp);
                if cleared_primary {
                    ctl_obs.bump_local();
                }
            }
            CoreEvent::RemoteInteractionResolved {
                host_id,
                thread_id,
                interaction_id,
                ..
            } => {
                // D09: resolve `shared_workspace_id` when uniquely identifiable from authoritative
                // model state; otherwise pass `None` so `clear_pending_reason_and_backup_for`
                // strictly preserves any colliding workspace still live in `pending_interactions`.
                let (resolved_sw, live_ws): (Option<String>, BTreeSet<String>) = {
                    let model = ui.model.borrow();
                    let live: BTreeSet<String> = collect_pending_requests(&model)
                        .into_iter()
                        .filter(|r| {
                            r.key.remote
                                && r.key.host == *host_id
                                && r.key.thread == *thread_id
                                && r.key.interaction == *interaction_id
                        })
                        .map(|r| r.key.workspace)
                        .collect();
                    let active_sw = model
                        .active_remote_thread
                        .as_ref()
                        .filter(|r| {
                            r.host_id == *host_id
                                && r.summary.thread_id == *thread_id
                                && !r.shared_workspace_id.is_empty()
                                && !live.contains(&r.shared_workspace_id)
                        })
                        .map(|r| r.shared_workspace_id.clone());
                    (active_sw, live)
                };
                let stored_ws_before =
                    ctl_obs.stored_remote_workspaces_for(host_id, thread_id, interaction_id);
                let ambiguous_multi_ws =
                    resolved_sw.is_none() && live_ws.is_empty() && stored_ws_before.len() >= 2;
                ctl_obs.clear_pending_reason_and_backup_for(
                    true,
                    host_id,
                    resolved_sw.as_deref(),
                    thread_id,
                    interaction_id,
                );
                let mut cmp = ctl_obs.pending_compare.borrow_mut();
                let cleared_primary = !ambiguous_multi_ws
                    && cmp.primary.as_ref().is_some_and(|r| {
                        r.key.remote
                            && r.key.host == *host_id
                            && r.key.thread == *thread_id
                            && r.key.interaction == *interaction_id
                            && match resolved_sw.as_deref() {
                                Some(sw) => r.key.workspace == sw,
                                None => !live_ws.contains(&r.key.workspace),
                            }
                    });
                if cleared_primary {
                    cmp.primary = None;
                }
                drop(cmp);
                if cleared_primary {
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
                // N05: restore backed-up rejection note if this error transitioned a pending
                // approval into `SharedSubmissionState::Failed(_)`.
                let _ = ctl_obs.restore_failed_pending_reason_backups(ui);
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
                    // P2-03 / F06: Only clear Library loading when `PageConsumer::LibraryInspector`
                    // no longer has a valid active/queued request in `page_coordinator` (never let
                    // a `PageConsumer::Transcript` main-stream failure wipe Library's own loading!).
                    let inspector_still_pending =
                        coord_has_any_inspector_work(&ui.page_coordinator.borrow());
                    if !inspector_still_pending {
                        ctl_obs.clear_library_history_loading();
                    }
                }
            }
            CoreEvent::OlderTranscriptPageLoaded(_) | CoreEvent::NewerTranscriptPageLoaded(_) => {
                // P2-03, P1-10, N08: Consume ONLY pages explicitly routed to
                // `PageConsumer::LibraryInspector` by `205`'s reducer, and strictly validate the
                // active `library_history_loading` target against the thread's current
                // authoritative workspace root (late pages after target switch or root migration
                // are strictly dropped and never indexed under the new root!).
                let _ = ctl_obs.consume_pending_library_inspector_page(ui, None);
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
        let cmd_id = spec.id;
        cx.ports
            .palette_commands
            .register_with_handler(spec, move |exec_cx| {
                let ctl_cmd = controller_for_store(&exec_cx.store);
                let _ = execute_workspace_command(exec_cx, &ctl_cmd, cmd_id, None);
            });
    }
}

/// Mounts the right inspector panel slot ONCE into `shell/layout.rs`.
pub fn mount(cx: FeatureCtx) -> AnyElement {
    let ctl = controller_for_store(&cx.store);
    shell::mount_workspace_shell(cx, ctl)
}
