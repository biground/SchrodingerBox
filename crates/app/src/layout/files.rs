//! `WorkbenchShell` methods coordinating the right-panel "文件" tab (`V3-17`):
//! - Strictly lazy single-level directory loading (only when "文件" tab is active and a folder is
//!   expanded; zero recursive scans, zero filesystem watchers).
//! - Hard remote-session guard (never reads local disk for remote host threads).
//! - Bounded single-file & Markdown Artifact read-only preview (`512 KiB` cap, binary detection).
//! - Right-click `@` path citation into the composer with Microsoft Pinyin IME guard.

use std::ops::Range;
use std::path::PathBuf;

use gpui::{Context, Window};
use gpui_base::TextSelection;
use workbench_core::command::UiCommand;
use workbench_core::model::files::{LocalFileLink, list_workspace_dir_for_tree};
use workbench_core::model::{
    DEFAULT_MAX_FILE_PREVIEW_BYTES, FileBrowseError, format_file_mention_token,
    is_ignored_workspace_dir, read_artifact_markdown_preview, read_workspace_file_preview,
};

use crate::right_panel::{FilesSubTab, RightPanelRoute, RightPanelViewTab};
use crate::right_panel::files::{
    CachedFilePreview, FileReveal, LibraryFilter, REMOTE_FILES_PERMISSION_DENIED_MESSAGE,
    RightPanelFilesState,
};

use super::WorkbenchShell;

impl WorkbenchShell {
    /// Returns the active local workspace root eligible for file browsing, or `None` when a remote
    /// host thread or remote new-thread draft is active or no local workspace is selected.
    pub(crate) fn eligible_local_files_root(&self) -> Option<String> {
        let is_remote = self.store.is_remote_composer_target();
        let ws_path = self.store.active_thread_workspace().map(|w| w.path.as_str());
        RightPanelFilesState::eligible_local_root(is_remote, ws_path)
    }

    /// Returns the active `(host_id, shared_workspace_id)` scope when viewing a remote thread or
    /// remote new-thread draft (`WO-119C-2`).
    pub(super) fn active_remote_files_scope(&self) -> Option<(String, String)> {
        if let Some(remote) = self.store.active_remote_thread.as_ref() {
            return Some((remote.host_id.clone(), remote.shared_workspace_id.clone()));
        }
        if let Some(draft) = self.store.remote_new_thread_draft.as_ref() {
            return Some((draft.host_id.clone(), draft.shared_workspace_id.clone()));
        }
        None
    }

    /// Applies the smart default right-panel tab (`Changes` > local `Files` / remote `Session`)
    /// whenever the user has not manually pinned a tab (`V4-21`).
    pub(super) fn sync_smart_default_right_panel_tab(&mut self) {
        let active_thread = self.store.active_display_thread();
        let has_active_thread = active_thread.is_some();
        let has_confirmed_changes =
            active_thread.is_some_and(|t| !t.confirmed_file_changes().is_empty());
        let is_remote = self.store.active_remote_thread().is_some();
        let next_tab = self.layout.apply_smart_default_right_panel_tab(
            has_confirmed_changes,
            is_remote,
            has_active_thread,
        );
        if self.right_panel_tab != next_tab {
            self.right_panel_tab = next_tab;
            if !self.last_right_panel_visible {
                self.pending_panel = false;
            }
        }
    }

    /// Synchronizes right-panel file tree & preview caches against the current local workspace /
    /// remote-session state. Releases cached `Entity<TextViewState>` whenever switching workspace,
    /// switching remote host/workspace, or returning to local (`V3-17` / `WO-119C-2`).
    pub(super) fn sync_right_files_workspace_state(&mut self, cx: &mut Context<Self>) {
        self.sync_smart_default_right_panel_tab();
        let next_remote_scope = self.active_remote_files_scope();
        let _ = self.right_files.sync_remote_scope(next_remote_scope.clone());
        let next_root = self.eligible_local_files_root();
        let prev_root = self.right_files.workspace_root.clone();
        if prev_root != next_root {
            self.right_files.reset_for_workspace_or_remote(next_root, cx);
        }
        if self.right_panel_tab == RightPanelViewTab::Files {
            if next_remote_scope.is_some() {
                self.ensure_remote_files_root_loaded(cx);
            } else {
                self.ensure_right_files_root_loaded(cx);
            }
        }
    }

    /// Lazily loads ONLY the workspace root's direct children once the user switches to "文件".
    /// Routes to remote `list_dir` RPC when in a remote context and never reads local disk for remote hosts.
    pub(super) fn ensure_right_files_root_loaded(&mut self, cx: &mut Context<Self>) {
        if self.active_remote_files_scope().is_some() {
            self.right_files.reset_for_workspace_or_remote(None, cx);
            self.ensure_remote_files_root_loaded(cx);
            return;
        }
        let Some(root) = self.eligible_local_files_root() else {
            if self.right_files.workspace_root.is_some() {
                self.right_files.reset_for_workspace_or_remote(None, cx);
            }
            return;
        };
        if self.right_files.workspace_root.as_deref() != Some(root.as_str()) {
            self.right_files
                .reset_for_workspace_or_remote(Some(root.clone()), cx);
        }
        if self.right_files.loaded_dirs.contains_key("")
            || self.right_files.loading_dirs.contains("")
        {
            return;
        }
        self.spawn_right_files_dir_load(root, String::new(), None, cx);
    }

    /// Lazily loads the remote authorized workspace root via `UiCommand::LoadRemoteWorkspaceDir` (`WO-119C-2`).
    pub(super) fn ensure_remote_files_root_loaded(&mut self, cx: &mut Context<Self>) {
        let Some((host_id, shared_workspace_id)) = self.active_remote_files_scope() else {
            self.right_files.sync_remote_scope(None);
            return;
        };
        self.right_files
            .sync_remote_scope(Some((host_id.clone(), shared_workspace_id.clone())));
        if let Some(caps) = self
            .store
            .remote_capabilities_for(&host_id, Some(&shared_workspace_id))
            && !caps.capabilities.allow_read_files
        {
            self.right_files.remote_files.permission_denied = true;
            self.right_files.remote_files.dir_error =
                Some(REMOTE_FILES_PERMISSION_DENIED_MESSAGE.to_string());
            self.right_files.remote_files.loaded_dirs.clear();
            self.right_files.clear_remote_preview();
            return;
        }
        if self.right_files.remote_files.loaded_dirs.contains_key("")
            || self.right_files.remote_files.loading_dir.is_some()
            || self.right_files.remote_files.permission_denied
        {
            return;
        }
        self.load_remote_workspace_dir(String::new(), cx);
    }

    /// Navigates into `relative_path` inside the active remote shared workspace (`""` for root).
    pub fn load_remote_workspace_dir(&mut self, relative_path: String, cx: &mut Context<Self>) {
        let Some((host_id, shared_workspace_id)) = self.active_remote_files_scope() else {
            self.right_files.sync_remote_scope(None);
            cx.notify();
            return;
        };
        self.right_files
            .sync_remote_scope(Some((host_id.clone(), shared_workspace_id.clone())));
        self.right_files.remote_files.current_dir = relative_path.clone();
        self.right_files.remote_files.dir_error = None;
        if self
            .right_files
            .remote_files
            .loaded_dirs
            .contains_key(&relative_path)
        {
            cx.notify();
            return;
        }
        self.right_files.remote_files.loading_dir = Some(relative_path.clone());
        if self.core_handle.is_some() {
            self.dispatch_core_command(UiCommand::LoadRemoteWorkspaceDir {
                host_id,
                shared_workspace_id,
                relative_path: (!relative_path.is_empty()).then_some(relative_path),
            });
        }
        cx.notify();
    }

    /// Refreshes the currently visible directory in the active remote shared workspace.
    pub fn refresh_remote_workspace_dir(&mut self, cx: &mut Context<Self>) {
        let Some((host_id, shared_workspace_id)) = self.active_remote_files_scope() else {
            self.right_files.sync_remote_scope(None);
            cx.notify();
            return;
        };
        self.right_files
            .sync_remote_scope(Some((host_id.clone(), shared_workspace_id.clone())));
        let cur = self.right_files.remote_files.current_dir.clone();
        self.right_files.remote_files.loaded_dirs.remove(&cur);
        self.right_files.remote_files.permission_denied = false;
        self.right_files.remote_files.dir_error = None;
        self.right_files.remote_files.loading_dir = Some(cur.clone());
        if self.core_handle.is_some() {
            self.dispatch_core_command(UiCommand::LoadRemoteWorkspaceDir {
                host_id,
                shared_workspace_id,
                relative_path: (!cur.is_empty()).then_some(cur),
            });
        }
        cx.notify();
    }

    /// Dispatches `UiCommand::ReadRemoteWorkspaceFile` to preview a single remote file read-only (`WO-119C-2`).
    pub fn open_remote_workspace_file_preview(
        &mut self,
        relative_path: String,
        cx: &mut Context<Self>,
    ) {
        let Some((host_id, shared_workspace_id)) = self.active_remote_files_scope() else {
            self.right_files.sync_remote_scope(None);
            cx.notify();
            return;
        };
        self.right_files
            .sync_remote_scope(Some((host_id.clone(), shared_workspace_id.clone())));
        self.right_files.remote_files.selected_file_path = Some(relative_path.clone());
        self.right_files.remote_files.preview_loading_path = Some(relative_path.clone());
        self.right_files.remote_files.preview_error = None;
        self.right_files.remote_files.preview_file = None;
        self.right_files.remote_preview = None;
        if self.core_handle.is_some() {
            self.dispatch_core_command(UiCommand::ReadRemoteWorkspaceFile {
                host_id,
                shared_workspace_id,
                relative_path,
            });
        }
        cx.notify();
    }

    pub fn close_remote_file_preview(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.right_files.clear_remote_preview();
        TextSelection::clear(window, cx);
        cx.notify();
    }

    /// Requests confirmed remote file changes for the active remote thread when permitted (`WO-119C-2`).
    pub(super) fn request_remote_thread_changes_if_eligible(&mut self) {
        let Some(remote) = self.store.active_remote_thread.as_ref() else {
            return;
        };
        let host_id = remote.host_id.clone();
        let thread_id = remote.summary.thread_id.clone();
        let sw_id = remote.shared_workspace_id.clone();
        if let Some(caps) = self.store.remote_capabilities_for(&host_id, Some(&sw_id))
            && !caps.capabilities.allow_read_diff
        {
            self.right_files.panel.remote_changes_denied = Some((host_id, thread_id));
            return;
        }
        if self.core_handle.is_some() {
            self.dispatch_core_command(UiCommand::LoadRemoteThreadChanges {
                host_id,
                thread_id,
                shared_workspace_id: Some(sw_id),
            });
        }
    }

    pub(crate) fn reveal_transcript_file(
        &mut self,
        link: LocalFileLink,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.store.is_remote_composer_target() {
            self.show_toast(
                crate::theme::ToastTone::Info,
                "远端会话无法定位本机文件",
                cx,
            );
            return;
        }
        let root = self.eligible_local_files_root();
        let Some(reveal) = FileReveal::from_link(link, root.as_deref()) else {
            self.show_toast(crate::theme::ToastTone::Info, "无法解析本机文件路径", cx);
            return;
        };
        let sub = reveal.sub_tab();
        let path = reveal.asset.display_path.clone();
        let show_ignored = reveal.needs_ignored_dirs();
        self.right_files.invalidate_tree_reveal();
        self.set_files_sub_tab(sub, window, cx);
        self.right_files.clear_preview();
        self.right_files.lightbox.update(cx, |lb, cx| lb.close(cx));
        let scope = self
            .store
            .active_display_thread()
            .map(|t| t.id.clone())
            .unwrap_or_else(|| "__draft__".to_string());
        self.library_search_input
            .update(cx, |input, cx| input.set_value("", window, cx));
        self.right_files.library.update(cx, |lib, cx| {
            lib.last_thread_key = Some(scope);
            lib.filter = LibraryFilter::All;
            lib.query.clear();
            lib.html_detail_key = None;
            lib.selected_asset_key = Some(reveal.asset.key.clone());
            lib.scroll.set_offset(Default::default());
            cx.notify();
        });
        self.right_files.revealed_file = Some(reveal);
        if sub == FilesSubTab::WorkspaceTree
            && let Some(root) = root
        {
            self.right_files.selected_path = Some(path.clone());
            if show_ignored && !self.right_files.show_ignored {
                self.right_files.show_ignored = true;
                self.refresh_right_panel_files_tree(cx);
            } else {
                // Re-read the chain even if a stale snapshot predates the build.
                self.spawn_right_files_dir_load(root, String::new(), Some(path), cx);
            }
        }
        cx.notify();
    }

    pub(crate) fn toggle_show_ignored_files(&mut self, cx: &mut Context<Self>) {
        self.right_files.show_ignored = !self.right_files.show_ignored;
        if !self.right_files.show_ignored {
            self.right_files
                .expanded_dirs
                .retain(|dir| !dir.split('/').any(is_ignored_workspace_dir));
        }
        self.refresh_right_panel_files_tree(cx);
    }

    /// Manually refreshes the workspace root and currently expanded directories (on-demand only,
    /// strictly zero background directory watchers).
    pub fn refresh_right_panel_files_tree(&mut self, cx: &mut Context<Self>) {
        let Some(root) = self.eligible_local_files_root() else {
            self.right_files.reset_for_workspace_or_remote(None, cx);
            cx.notify();
            return;
        };
        let target = self
            .right_files
            .revealed_file
            .as_ref()
            .and_then(|file| file.workspace_target(self.right_files.selected_path.as_deref()))
            .map(str::to_owned);
        self.right_files.invalidate_tree_reveal();
        // The reveal itself reloads its ancestors in order. Refresh other expanded folders
        // independently, without racing a second request for the same directory.
        let expanded: Vec<String> = self
            .right_files
            .expanded_dirs
            .iter()
            .filter(|dir| {
                !target
                    .as_ref()
                    .is_some_and(|path| std::path::Path::new(path).starts_with(dir))
            })
            .cloned()
            .collect();
        self.right_files.loaded_dirs.clear();
        self.right_files.loading_dirs.clear();
        self.right_files.dir_tasks.clear();
        self.right_files.root_error = None;
        self.spawn_right_files_dir_load(root.clone(), String::new(), target, cx);
        self.right_files
            .reveal_requests
            .track_refresh_dirs(&expanded);
        for dir in expanded {
            self.spawn_right_files_dir_load(root.clone(), dir, None, cx);
        }
        cx.notify();
    }

    pub(crate) fn cancel_file_tree_scroll(&mut self) {
        self.right_files.reveal_requests.cancel_scroll();
    }

    pub(crate) fn file_preview_target(&self, cx: &gpui::App) -> (u64, Option<String>) {
        // Selecting a Library tile (image or HTML) need not change the tree selection.
        (
            self.right_files.reveal_requests.generation(),
            self.right_files.library.read(cx).selected_asset_key.clone(),
        )
    }

    pub(super) fn on_file_tree_dir_expanded(&mut self, dir_rel: String, cx: &mut Context<Self>) {
        if RightPanelFilesState::is_placeholder_id(&dir_rel) {
            return;
        }
        self.right_files.expanded_dirs.insert(dir_rel.clone());
        let Some(root) = self.eligible_local_files_root() else {
            return;
        };
        if self.right_files.loaded_dirs.contains_key(&dir_rel)
            || self.right_files.loading_dirs.contains(&dir_rel)
        {
            return;
        }
        self.spawn_right_files_dir_load(root, dir_rel, None, cx);
    }

    pub(super) fn on_file_tree_dir_collapsed(&mut self, dir_rel: String) {
        self.right_files.expanded_dirs.remove(&dir_rel);
    }

    fn spawn_right_files_dir_load(
        &mut self,
        expected_root: String,
        dir_rel: String,
        reveal_path: Option<String>,
        cx: &mut Context<Self>,
    ) {
        self.right_files.loading_dirs.insert(dir_rel.clone());
        let show_ignored = self.right_files.show_ignored;
        let request = reveal_path.as_ref().map(|_| {
            let generation = self.right_files.reveal_requests.start(&dir_rel);
            let thread = self.store.active_display_thread().map(|t| t.id.clone());
            (generation, thread)
        });
        let refresh_generation = self.right_files.reveal_requests.generation();
        let selected = reveal_path.clone();
        let root_path = PathBuf::from(&expected_root);
        let dir_for_bg = dir_rel.clone();
        let dir_for_cb = dir_rel.clone();
        let task = cx.spawn(async move |weak, cx| {
            let result = cx
                .background_executor()
                .spawn(async move {
                    list_workspace_dir_for_tree(
                        &root_path,
                        &dir_for_bg,
                        show_ignored,
                        selected.as_deref(),
                    )
                })
                .await;
            let _ = weak.update(cx, |this, cx| {
                if this.store.is_remote_composer_target()
                    || this.right_files.show_ignored != show_ignored
                    || this.right_files.workspace_root.as_deref() != Some(expected_root.as_str())
                {
                    return;
                }
                // An old callback must not remove a newer task for the same directory,
                // install a stale listing or change selection/scroll state.
                if let Some((generation, thread)) = request
                    && !this.right_files.reveal_requests.finish(
                        generation,
                        &dir_for_cb,
                        thread.as_deref(),
                        this.store.active_display_thread().map(|t| t.id.as_str()),
                    )
                {
                    return;
                }
                this.right_files.loading_dirs.remove(&dir_for_cb);
                this.right_files.dir_tasks.remove(&dir_for_cb);
                if reveal_path.is_some() && reveal_path != this.right_files.selected_path {
                    this.cancel_file_tree_scroll();
                    return;
                }
                let realign = this
                    .right_files
                    .reveal_requests
                    .finish_refresh_dir(refresh_generation, &dir_for_cb);
                match result {
                    Ok(listing) => {
                        if dir_for_cb.is_empty() {
                            this.right_files.root_error = None;
                        }
                        let child = reveal_path
                            .as_deref()
                            .and_then(|path| listing.reveal_child(path))
                            .map(str::to_owned);
                        this.right_files.loaded_dirs.insert(dir_for_cb, listing);
                        this.right_files.sync_tree_items(cx);
                        if let Some(target) = reveal_path {
                            match child {
                                Some(rel) if rel == target => {
                                    this.right_files.scroll_to_selected_file()
                                }
                                Some(dir) => {
                                    this.right_files.expanded_dirs.insert(dir.clone());
                                    this.spawn_right_files_dir_load(
                                        expected_root,
                                        dir,
                                        Some(target),
                                        cx,
                                    );
                                }
                                None => {
                                    this.cancel_file_tree_scroll();
                                    this.show_toast(
                                        crate::theme::ToastTone::Info,
                                        "目录中未找到目标文件，请检查路径或刷新",
                                        cx,
                                    );
                                }
                            }
                        }
                    }
                    Err(err) => {
                        if reveal_path.is_some() {
                            this.cancel_file_tree_scroll();
                        }
                        if dir_for_cb.is_empty() {
                            this.right_files.root_error = Some(err.to_string());
                        } else if reveal_path.is_some() {
                            this.show_toast(crate::theme::ToastTone::Error, err.to_string(), cx);
                        }
                    }
                }
                if realign {
                    this.right_files.scroll_to_selected_file();
                }
                cx.notify();
            });
        });
        self.right_files.dir_tasks.insert(dir_rel, task);
    }

    #[allow(dead_code)]
    pub fn toggle_right_files_dir(&mut self, dir_rel: String, cx: &mut Context<Self>) {
        if self.right_files.expanded_dirs.contains(&dir_rel) {
            self.on_file_tree_dir_collapsed(dir_rel);
            self.right_files.sync_tree_items(cx);
            cx.notify();
        } else {
            self.on_file_tree_dir_expanded(dir_rel, cx);
            cx.notify();
        }
    }

    pub fn toggle_right_files_tree_collapsed(&mut self, cx: &mut Context<Self>) {
        self.right_files.tree_collapsed_for_preview = !self.right_files.tree_collapsed_for_preview;
        cx.notify();
    }

    pub fn close_right_file_preview(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.right_files.clear_preview();
        if let Some(reveal) = &self.right_files.revealed_file
            && reveal.sub_tab() == FilesSubTab::WorkspaceTree
        {
            self.right_files.selected_path = Some(reveal.asset.display_path.clone());
        }
        TextSelection::clear(window, cx);
        cx.notify();
    }

    /// Asynchronously loads a read-only preview for a file clicked in the workspace file tree.
    pub fn open_workspace_file_preview(&mut self, relative_path: String, cx: &mut Context<Self>) {
        if RightPanelFilesState::is_placeholder_id(&relative_path) {
            return;
        }
        let Some(root) = self.eligible_local_files_root() else {
            self.right_files.reset_for_workspace_or_remote(None, cx);
            cx.notify();
            return;
        };
        if self.right_files.workspace_root.as_deref() != Some(root.as_str()) {
            self.right_files
                .reset_for_workspace_or_remote(Some(root.clone()), cx);
        }
        if self.right_files.selected_path.as_ref() != Some(&relative_path) {
            self.right_files.invalidate_tree_reveal();
        }
        self.right_files.selected_path = Some(relative_path.clone());
        self.right_files.preview_loading_path = Some(relative_path.clone());
        self.right_files.preview_error = None;
        self.right_files.preview = None;
        let expected_root = root.clone();
        let expected_path = relative_path.clone();
        let root_path = PathBuf::from(&root);
        let rel_for_bg = relative_path;

        self.right_files.preview_task = Some(cx.spawn(async move |weak, cx| {
            let result = cx
                .background_executor()
                .spawn(async move {
                    read_workspace_file_preview(&root_path, &rel_for_bg, DEFAULT_MAX_FILE_PREVIEW_BYTES)
                })
                .await;
            let _ = weak.update(cx, |this, cx| {
                this.finish_file_preview_load(&expected_root, &expected_path, result, cx);
            });
        }));
        cx.notify();
    }

    /// Opens a Markdown Artifact (from a succeeded tool card `[预览]` button) directly in the
    /// right-panel "文件" tab with V3-11 `TextView` selection & inline annotation enabled (`V3-17`).
    pub fn open_artifact_preview(
        &mut self,
        raw_path: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // Ensure right panel (or right overlay drawer on ultra-narrow windows) is visible and switched to "文件".
        let vw = f32::from(window.viewport_size().width);
        self.layout.ensure_right_panel_visible(vw);
        self.last_right_panel_visible = self.layout.metrics(vw, 900.0).right_panel_visible;
        self.select_right_tab(RightPanelViewTab::Files, window, cx);

        if self.store.active_remote_thread.is_some() {
            self.right_files.reset_for_workspace_or_remote(None, cx);
            cx.notify();
            return;
        }
        self.start_artifact_preview_load(raw_path, None, cx);
    }

    /// Opens or focuses a previewed file when jumping from a draft/submitted annotation card.
    pub(super) fn open_file_preview_for_annotation_jump(
        &mut self,
        raw_path: String,
        range: Range<usize>,
        cx: &mut Context<Self>,
    ) {
        self.open_right_route(
            RightPanelRoute::Files(FilesSubTab::Library),
            true,
            None,
            cx,
        );
        if self.store.active_remote_thread.is_some() {
            self.right_files.reset_for_workspace_or_remote(None, cx);
            cx.notify();
            return;
        }
        self.ensure_right_files_root_loaded(cx);

        if let Some(ref cached) = self.right_files.preview
            && cached.doc.relative_path == raw_path
        {
            cached.reveal_source_range(range, cx);
            cx.notify();
            return;
        }
        self.start_artifact_preview_load(raw_path, Some(range), cx);
    }

    fn start_artifact_preview_load(
        &mut self,
        raw_path: String,
        reveal_range: Option<Range<usize>>,
        cx: &mut Context<Self>,
    ) {
        let root_opt = self.eligible_local_files_root();
        let expected_root = root_opt.clone().unwrap_or_default();
        if let Some(ref root) = root_opt
            && self.right_files.workspace_root.as_deref() != Some(root.as_str())
        {
            self.right_files
                .reset_for_workspace_or_remote(Some(root.clone()), cx);
        }
        self.right_files.invalidate_tree_reveal();
        self.ensure_right_files_root_loaded(cx);

        self.right_files.selected_path = Some(raw_path.clone());
        self.right_files.preview_loading_path = Some(raw_path.clone());
        self.right_files.preview_error = None;
        self.right_files.preview = None;
        self.right_files.pending_reveal_range = reveal_range.map(|r| (raw_path.clone(), r));
        let expected_path = raw_path.clone();
        let root_buf = root_opt.map(PathBuf::from);
        let path_for_bg = raw_path;

        self.right_files.preview_task = Some(cx.spawn(async move |weak, cx| {
            let result = cx
                .background_executor()
                .spawn(async move {
                    read_artifact_markdown_preview(
                        root_buf.as_deref(),
                        &path_for_bg,
                        DEFAULT_MAX_FILE_PREVIEW_BYTES,
                    )
                })
                .await;
            let _ = weak.update(cx, |this, cx| {
                this.finish_file_preview_load(&expected_root, &expected_path, result, cx);
            });
        }));
        cx.notify();
    }

    fn finish_file_preview_load(
        &mut self,
        expected_root: &str,
        expected_path: &str,
        result: Result<workbench_core::model::FilePreviewDocument, FileBrowseError>,
        cx: &mut Context<Self>,
    ) {
        if self.store.active_remote_thread.is_some() {
            self.right_files.reset_for_workspace_or_remote(None, cx);
            cx.notify();
            return;
        }
        let current_root = self.eligible_local_files_root().unwrap_or_default();
        if current_root != expected_root
            || self.right_files.preview_loading_path.as_deref() != Some(expected_path)
        {
            return;
        }
        self.right_files.preview_task = None;
        self.right_files.preview_loading_path = None;
        match result {
            Ok(doc) => {
                self.right_files.selected_path = Some(doc.relative_path.clone());
                let cached = CachedFilePreview::from_document(doc, cx);
                if let Some((pending_path, range)) = self.right_files.pending_reveal_range.take()
                    && (pending_path == cached.doc.relative_path || pending_path == expected_path)
                {
                    cached.reveal_source_range(range, cx);
                } else if let Some(file) = &self.right_files.revealed_file
                    && file.asset.display_path == expected_path
                    && let Some(lines) = &file.lines
                    && let Some(range) = cached.doc.source_range_for_lines(lines)
                {
                    cached.reveal_source_range(range, cx);
                }
                self.right_files.preview = Some(cached);
                self.right_files.preview_error = None;
            }
            Err(err) => {
                self.right_files.preview = None;
                self.right_files.pending_reveal_range = None;
                self.right_files.preview_error = Some(err.to_string());
            }
        }
        cx.notify();
    }

    /// Inserts `@relative/path ` (reusing V3-15 `format_file_mention_token`) into the active
    /// composer draft without disturbing active Microsoft Pinyin IME composition (`V3-17`).
    pub fn insert_file_path_mention_to_composer(
        &mut self,
        relative_path: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // Strict Microsoft Pinyin IME guard: never call `set_value` while composing.
        if self.composer_textarea.read(cx).is_composing() {
            return;
        }
        let token = format_file_mention_token(&relative_path);
        if token.trim().is_empty() {
            return;
        }
        let current_text = self.composer_textarea.read(cx).value().to_string();
        let next_text = if current_text.is_empty() || current_text.ends_with(char::is_whitespace) {
            format!("{current_text}{token}")
        } else {
            format!("{current_text} {token}")
        };
        let active_key = self.store.active_composer_draft_key();
        let payload = self
            .store
            .set_draft_text(active_key.as_deref(), next_text.clone());
        if self.core_handle.is_some() {
            self.schedule_draft_save(payload, cx);
        }
        self.composer_textarea.update(cx, |textarea, cx| {
            textarea.set_value(next_text, window, cx);
            textarea.focus(window, cx);
        });
        cx.notify();
    }
}
