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
use workbench_core::command::CoreEvent;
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
use crate::shell::shortcuts::ShellFocusRegion;
use crate::store::UiStore;
use crate::theme::ToastTone;

use self::diff_preflight::{
    DiffAnchor, DiffPreflightCoordinator, DiffPreflightReviewer, GitRow, GitSnapshot, git_snapshot,
};
use self::files_library::{LibraryFilter, load_or_capture_html_snapshot_blocking};
use self::files_tree::{
    RemoteFileBrowserState, dispatch_load_remote_dir, dispatch_read_remote_file,
    is_permission_denied_message,
};
use self::review_diff::DiffSectionMode;
use self::review_pending::{PendingCompareState, PendingRequest, PendingTarget};

thread_local! {
    /// Per-`UiStore` controller registry keyed by `Rc::as_ptr(&store) as usize` so `install(cx)`
    /// and `mount(cx)` share the exact same controller instance (and isolated unit tests never
    /// collide across different `UiStore` instances).
    static CONTROLLERS: RefCell<BTreeMap<usize, Rc<WorkspaceController>>> =
        const { RefCell::new(BTreeMap::new()) };
}

fn store_key(store: &UiStore) -> usize {
    store as *const UiStore as usize
}

pub(crate) fn controller_for_store(store: &Rc<UiStore>) -> Rc<WorkspaceController> {
    let key = store_key(store);
    CONTROLLERS.with(|reg| {
        let mut map = reg.borrow_mut();
        if let Some(existing) = map.get(&key) {
            return Rc::clone(existing);
        }
        let ctl = Rc::new(WorkspaceController::new());
        map.insert(key, Rc::clone(&ctl));
        ctl
    })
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

    /// Pending approval/question selection, Compare View, and rejection note draft.
    pub pending_compare: RefCell<PendingCompareState>,
    pub pending_expanded_reason: RefCell<Option<PendingTarget>>,
    pub pending_reason_draft: RefCell<String>,

    /// Confirmed diff collapse/full-expand keys, focus path, read-mark tracking & Worktree Git state.
    pub collapsed_diff_keys: RefCell<BTreeSet<String>>,
    pub focus_change_path: RefCell<Option<String>>,
    pub marked_changes_read_threads: RefCell<BTreeSet<String>>,
    pub remote_changes_denied: RefCell<Option<(String, String)>>,
    pub git_snapshot: RefCell<Option<Result<GitSnapshot, String>>>,
    pub selected_git_row: RefCell<Option<GitRow>>,
    pub diff_editor: RefCell<Option<(DiffAnchor, String)>>,
    next_diff_ann_seq: RefCell<u64>,

    /// Isolated `PageConsumer::LibraryInspector` history pages (never touches main transcript).
    pub inspector_pages: RefCell<Vec<TranscriptPage>>,
    pub selected_asset_key: RefCell<Option<String>>,
    pub html_detail_key: RefCell<Option<String>>,
    pub html_snapshot_cache: RefCell<BTreeMap<String, Option<PathBuf>>>,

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
            pending_reason_draft: RefCell::new(String::new()),
            collapsed_diff_keys: RefCell::new(BTreeSet::new()),
            focus_change_path: RefCell::new(None),
            marked_changes_read_threads: RefCell::new(BTreeSet::new()),
            remote_changes_denied: RefCell::new(None),
            git_snapshot: RefCell::new(None),
            selected_git_row: RefCell::new(None),
            diff_editor: RefCell::new(None),
            next_diff_ann_seq: RefCell::new(1),
            inspector_pages: RefCell::new(Vec::new()),
            selected_asset_key: RefCell::new(None),
            html_detail_key: RefCell::new(None),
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

    pub fn route_for_tab(&self, tab: RightPanelTab) -> RightPanelRoute {
        RightPanelRoute::from_tab(
            tab,
            *self.last_review_sub.borrow(),
            *self.last_files_sub.borrow(),
            *self.last_session_sub.borrow(),
        )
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
        self.pending_compare.borrow_mut().primary = Some(req);
        self.bump_local();
    }

    pub fn clear_selected_pending(&self) {
        self.pending_compare.borrow_mut().primary = None;
        *self.pending_expanded_reason.borrow_mut() = None;
        self.pending_reason_draft.borrow_mut().clear();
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

    pub fn set_pending_reason_draft(&self, text: String) {
        *self.pending_reason_draft.borrow_mut() = text;
    }

    pub fn take_pending_reason_note(&self) -> Option<String> {
        let raw = std::mem::take(&mut *self.pending_reason_draft.borrow_mut());
        let trimmed = raw.trim();
        (!trimmed.is_empty()).then(|| trimmed.to_owned())
    }

    // ---- Confirmed Diff & Worktree Git ----

    pub fn mark_changes_read_if_unseen(&self, thread_id: &str) -> bool {
        self.marked_changes_read_threads
            .borrow_mut()
            .insert(thread_id.to_owned())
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
        if model.is_remote_composer_target() {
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

    pub fn set_diff_section_mode(&self, mode: DiffSectionMode, cx: &FeatureCtx) {
        self.diff_section_mode.set(mode);
        if mode == DiffSectionMode::WorktreeGit && self.git_snapshot.borrow().is_none() {
            self.refresh_git(cx, None);
        } else {
            self.bump_local();
        }
    }

    pub fn refresh_git(&self, cx: &FeatureCtx, selected: Option<GitRow>) {
        if let Some(ref row) = selected {
            *self.selected_git_row.borrow_mut() = Some(row.clone());
        }
        let effective_row = selected.or_else(|| self.selected_git_row.borrow().clone());
        let Some(dir) = self.resolve_local_git_dir(&cx.store) else {
            *self.git_snapshot.borrow_mut() = None;
            self.bump_local();
            return;
        };

        if nsh_core::element::try_os().is_some() {
            let ctl = controller_for_store(&cx.store);
            let row_bg = effective_row.clone();
            let dir_bg = dir.clone();
            let _task = spawn(async move {
                let res = blocking(move || git_snapshot(&dir_bg, row_bg.as_ref())).await;
                if let Ok(snap_res) = res {
                    *ctl.git_snapshot.borrow_mut() = Some(snap_res);
                    ctl.bump_local();
                }
            });
        } else {
            let snap_res = git_snapshot(&dir, effective_row.as_ref());
            *self.git_snapshot.borrow_mut() = Some(snap_res);
            self.bump_local();
        }
    }

    pub fn open_diff_editor(&self, anchor: DiffAnchor) {
        *self.diff_editor.borrow_mut() = Some((anchor, String::new()));
        self.bump_local();
    }

    pub fn update_diff_editor_note(&self, note: String) {
        if let Some((_, ref mut existing)) = *self.diff_editor.borrow_mut() {
            *existing = note;
        }
    }

    pub fn cancel_diff_editor(&self) {
        *self.diff_editor.borrow_mut() = None;
        self.bump_local();
    }

    pub fn save_diff_editor(&self, cx: &FeatureCtx) {
        let Some((anchor, raw_note)) = self.diff_editor.borrow().clone() else {
            return;
        };
        let note = raw_note.trim().to_owned();
        if note.is_empty() {
            return;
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
        *self.diff_editor.borrow_mut() = None;
        self.preflight.invalidate_draft(&thread);
        cx.dispatch(UiIntent::MutateDraft {
            target_owner: Some(thread),
            expected_version: None,
            mutation: DraftMutation::UpsertAnnotation(ann),
        });
        self.bump_local();
    }

    // ---- Library Inspector Pagination & HTML Snapshot ----

    pub fn ingest_inspector_page(&self, page: TranscriptPage) {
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

    pub fn open_html_detail(&self, key: String, resolved_path: Option<PathBuf>) {
        *self.html_detail_key.borrow_mut() = Some(key.clone());
        if let Some(path) = resolved_path
            && !self.html_snapshot_cache.borrow().contains_key(&key)
        {
            let snap = load_or_capture_html_snapshot_blocking(&path);
            self.html_snapshot_cache.borrow_mut().insert(key, snap);
        }
        self.bump_local();
    }

    pub fn close_html_detail(&self) {
        if self.html_detail_key.borrow_mut().take().is_some() {
            self.bump_local();
        }
    }

    // ---- Local Lazy Directory Tree & Preview ----

    pub fn ensure_local_tree_root_loaded(&self, root: &str) {
        let changed_root = self.local_workspace_root.borrow().as_deref() != Some(root);
        if changed_root {
            *self.local_workspace_root.borrow_mut() = Some(root.to_owned());
            self.loaded_dirs.borrow_mut().clear();
            self.expanded_dirs.borrow_mut().clear();
            self.loading_dirs.borrow_mut().clear();
            *self.local_tree_error.borrow_mut() = None;
            *self.local_preview.borrow_mut() = None;
            *self.local_preview_error.borrow_mut() = None;
            *self.selected_tree_path.borrow_mut() = None;
        }
        if !self.loaded_dirs.borrow().contains_key("") && !self.loading_dirs.borrow().contains("") {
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
        let _ = cx
            .store
            .toast
            .borrow_mut()
            .show(ToastTone::Success, toast_msg);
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
            CoreEvent::RemoteThreadChangesLoaded {
                host_id, thread_id, ..
            } => {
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
            CoreEvent::PairedPeerRevocationUpdated {
                host_id,
                revoked: true,
                ..
            }
            | CoreEvent::PairedPeerRemoved { host_id, .. } => {
                if ctl_obs.remote_files.borrow_mut().clear_if_host(host_id) {
                    ctl_obs.bump_local();
                }
            }
            CoreEvent::Error { operation, message } => {
                let scope = ctl_obs.remote_files.borrow().scope.clone();
                if let Some((h, sw)) = scope {
                    if operation.contains("LoadRemoteWorkspaceDir") {
                        if ctl_obs
                            .remote_files
                            .borrow_mut()
                            .apply_dir_error(&h, &sw, message)
                        {
                            ctl_obs.bump_local();
                        }
                    } else if operation.contains("ReadRemoteWorkspaceFile") {
                        if ctl_obs
                            .remote_files
                            .borrow_mut()
                            .apply_file_error(&h, &sw, message)
                        {
                            ctl_obs.bump_local();
                        }
                    } else if operation.contains("LoadRemoteThreadChanges")
                        && is_permission_denied_message(message)
                        && let Some(remote) = ui.model.borrow().active_remote_thread.as_ref()
                    {
                        *ctl_obs.remote_changes_denied.borrow_mut() =
                            Some((remote.host_id.clone(), remote.summary.thread_id.clone()));
                        ctl_obs.bump_local();
                    }
                }
            }
            CoreEvent::OlderTranscriptPageLoaded(_) | CoreEvent::NewerTranscriptPageLoaded(_) => {
                // Consume ONLY pages explicitly routed to `PageConsumer::LibraryInspector` by
                // `205`'s reducer (which stores them in `ui.transient.library_inspector_page`
                // without mutating `PageConsumer::Transcript` or `thread.transcript`).
                let inspector_page = ui.transient.borrow_mut().library_inspector_page.take();
                if let Some(page) = inspector_page {
                    ctl_obs.ingest_inspector_page(page);
                }
            }
            CoreEvent::TurnChangesUpdated { thread_id, .. } => {
                ctl_obs
                    .marked_changes_read_threads
                    .borrow_mut()
                    .remove(thread_id);
                ctl_obs.bump_local();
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
