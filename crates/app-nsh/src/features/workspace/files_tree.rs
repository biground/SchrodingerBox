//! `文件 -> 工作区目录` sub-tab: strictly lazy single-level local directory browser + bounded
//! read-only 512 KiB file preview + `(host_id, shared_workspace_id)`-isolated remote read-only
//! workspace browser (`WO-211`).

use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::rc::Rc;

use nsh_core::prelude::*;
use workbench_core::command::UiCommand;
use workbench_core::model::{
    FilePreviewContent, FilePreviewDocument, FileTreeNodeKind, WorkspaceDirListing,
    format_file_mention_token, format_file_size_label,
};
use workbench_core::peer::RemoteDirEntry;

use crate::contracts::{DraftMutation, FeatureCtx, UiIntent};
use crate::platform_open::{open_file_in_os, reveal_file_in_os};
use crate::theme::{NshTheme, ToastTone, current_theme, with_neutral_focus};

use super::{WorkspaceController, show_workspace_toast};

pub const REMOTE_FILES_PERMISSION_DENIED_MESSAGE: &str = "当前远端授权未开放文件浏览";

/// Returns `true` when an RPC error indicates `403 permission_denied` / missing capability.
pub fn is_permission_denied_message(message: &str) -> bool {
    let lower = message.to_ascii_lowercase();
    lower.contains("403")
        || lower.contains("permission_denied")
        || lower.contains("allow_read_files")
        || lower.contains("allow_read_diff")
}

/// Sanitized metadata for an actively previewed remote read-only file (`WO-119C-2`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemoteFilePreviewMeta {
    pub host_id: String,
    pub shared_workspace_id: String,
    pub relative_path: String,
    pub content: String,
    pub total_bytes: u64,
    pub truncated: bool,
    pub is_binary: bool,
}

/// Strictly `(host_id, shared_workspace_id)`-isolated state for remote read-only file browsing.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RemoteFileBrowserState {
    pub scope: Option<(String, String)>,
    pub current_dir: String,
    pub loaded_dirs: BTreeMap<String, Vec<RemoteDirEntry>>,
    pub loading_dir: Option<String>,
    pub dir_error: Option<String>,
    pub permission_denied: bool,
    pub selected_file_path: Option<String>,
    pub preview_loading_path: Option<String>,
    pub preview_error: Option<String>,
    pub preview_file: Option<RemoteFilePreviewMeta>,
}

impl RemoteFileBrowserState {
    pub fn clear(&mut self) {
        self.scope = None;
        self.current_dir.clear();
        self.loaded_dirs.clear();
        self.loading_dir = None;
        self.dir_error = None;
        self.permission_denied = false;
        self.clear_preview();
    }

    pub fn clear_preview(&mut self) {
        self.selected_file_path = None;
        self.preview_loading_path = None;
        self.preview_error = None;
        self.preview_file = None;
    }

    pub fn sync_scope(&mut self, next_scope: Option<(String, String)>) -> bool {
        let normalized = next_scope.and_then(|(h, sw)| {
            let h = h.trim().to_owned();
            let sw = sw.trim().to_owned();
            (!h.is_empty() && !sw.is_empty()).then_some((h, sw))
        });
        if self.scope == normalized {
            return false;
        }
        self.clear();
        self.scope = normalized;
        true
    }

    pub fn clear_if_host(&mut self, host_id: &str) -> bool {
        if self.scope.as_ref().is_some_and(|(h, _)| h == host_id) {
            self.clear();
            true
        } else {
            false
        }
    }

    pub fn matches_scope(&self, host_id: &str, shared_workspace_id: &str) -> bool {
        self.scope
            .as_ref()
            .is_some_and(|(h, sw)| h == host_id && sw == shared_workspace_id)
    }

    pub fn apply_dir_loaded(
        &mut self,
        host_id: &str,
        shared_workspace_id: &str,
        relative_path: String,
        entries: Vec<RemoteDirEntry>,
    ) -> bool {
        if !self.matches_scope(host_id, shared_workspace_id) {
            return false;
        }
        if self.loading_dir.as_deref() == Some(relative_path.as_str()) {
            self.loading_dir = None;
        }
        self.dir_error = None;
        self.permission_denied = false;
        self.current_dir = relative_path.clone();
        self.loaded_dirs.insert(relative_path, entries);
        true
    }

    #[allow(clippy::too_many_arguments)]
    pub fn apply_file_loaded(
        &mut self,
        host_id: &str,
        shared_workspace_id: &str,
        relative_path: String,
        content: String,
        total_bytes: u64,
        truncated: bool,
        is_binary: bool,
    ) -> bool {
        if !self.matches_scope(host_id, shared_workspace_id) {
            return false;
        }
        self.preview_loading_path = None;
        self.preview_error = None;
        self.selected_file_path = Some(relative_path.clone());
        self.preview_file = Some(RemoteFilePreviewMeta {
            host_id: host_id.to_owned(),
            shared_workspace_id: shared_workspace_id.to_owned(),
            relative_path,
            content,
            total_bytes,
            truncated,
            is_binary,
        });
        true
    }

    pub fn apply_dir_error(
        &mut self,
        host_id: &str,
        shared_workspace_id: &str,
        message: &str,
    ) -> bool {
        if !self.matches_scope(host_id, shared_workspace_id) {
            return false;
        }
        self.loading_dir = None;
        if is_permission_denied_message(message) {
            self.permission_denied = true;
            self.dir_error = Some(REMOTE_FILES_PERMISSION_DENIED_MESSAGE.to_owned());
            self.loaded_dirs.clear();
            self.clear_preview();
        } else {
            self.dir_error = Some(message.to_owned());
        }
        true
    }

    pub fn apply_file_error(
        &mut self,
        host_id: &str,
        shared_workspace_id: &str,
        message: &str,
    ) -> bool {
        if !self.matches_scope(host_id, shared_workspace_id) {
            return false;
        }
        self.preview_loading_path = None;
        self.preview_file = None;
        if is_permission_denied_message(message) {
            self.permission_denied = true;
            self.preview_error = Some(REMOTE_FILES_PERMISSION_DENIED_MESSAGE.to_owned());
        } else {
            self.preview_error = Some(message.to_owned());
        }
        true
    }

    pub fn parent_dir(&self) -> Option<String> {
        if self.current_dir.is_empty() {
            return None;
        }
        match self.current_dir.rsplit_once('/') {
            Some((parent, _)) => Some(parent.to_owned()),
            None => Some(String::new()),
        }
    }

    pub fn current_entries(&self) -> &[RemoteDirEntry] {
        self.loaded_dirs
            .get(&self.current_dir)
            .map(Vec::as_slice)
            .unwrap_or(&[])
    }
}

/// Flattened visible row in the local lazy workspace directory tree.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LocalTreeRow {
    pub depth: usize,
    pub relative_path: String,
    pub name: String,
    pub kind: FileTreeNodeKind,
    pub size_bytes: Option<u64>,
    pub expanded: bool,
    pub loading: bool,
}

/// Recursively flattens ONLY currently expanded directories from `loaded_dirs` (zero disk I/O).
pub fn collect_visible_local_tree_rows(
    loaded_dirs: &BTreeMap<String, WorkspaceDirListing>,
    expanded_dirs: &BTreeSet<String>,
    loading_dirs: &BTreeSet<String>,
) -> Vec<LocalTreeRow> {
    fn walk(
        dir_rel: &str,
        depth: usize,
        loaded_dirs: &BTreeMap<String, WorkspaceDirListing>,
        expanded_dirs: &BTreeSet<String>,
        loading_dirs: &BTreeSet<String>,
        out: &mut Vec<LocalTreeRow>,
    ) {
        let Some(listing) = loaded_dirs.get(dir_rel) else {
            return;
        };
        for entry in &listing.entries {
            let expanded = entry.kind == FileTreeNodeKind::Directory
                && expanded_dirs.contains(&entry.relative_path);
            let loading = entry.kind == FileTreeNodeKind::Directory
                && loading_dirs.contains(&entry.relative_path);
            out.push(LocalTreeRow {
                depth,
                relative_path: entry.relative_path.clone(),
                name: entry.name.clone(),
                kind: entry.kind,
                size_bytes: entry.size_bytes,
                expanded,
                loading,
            });
            if expanded {
                walk(
                    &entry.relative_path,
                    depth + 1,
                    loaded_dirs,
                    expanded_dirs,
                    loading_dirs,
                    out,
                );
            }
        }
    }

    let mut out = Vec::new();
    walk("", 0, loaded_dirs, expanded_dirs, loading_dirs, &mut out);
    out
}

/// Renders the `文件 -> 工作区目录` sub-tab (routing automatically between local & remote mode).
pub fn render_workspace_tree_subtab(cx: FeatureCtx, ctl: Rc<WorkspaceController>) -> AnyElement {
    let theme = current_theme();
    let ui_font = px(theme.typo.ui_sm_size.max(15.));
    let code_font = px(theme.typo.code_size.max(13.));

    let (remote_scope, remote_host_label, local_ws_name, local_ws_path) = {
        let model = cx.store.model.borrow();
        if let Some(remote) = model.active_remote_thread.as_ref() {
            (
                Some((remote.host_id.clone(), remote.shared_workspace_id.clone())),
                Some(remote.host_display_name.clone()),
                None,
                None,
            )
        } else if let Some(draft) = model.remote_new_thread_draft.as_ref() {
            (
                Some((draft.host_id.clone(), draft.shared_workspace_id.clone())),
                Some(draft.host_display_name.clone()),
                None,
                None,
            )
        } else {
            let ws = model.active_thread_workspace();
            (
                None,
                None,
                ws.map(|w| w.name.clone()),
                ws.map(|w| w.path.clone()),
            )
        }
    };

    if let Some((host_id, shared_workspace_id)) = remote_scope {
        return render_remote_workspace_tree(
            cx,
            ctl,
            &theme,
            ui_font,
            code_font,
            host_id,
            shared_workspace_id,
            remote_host_label.unwrap_or_else(|| "远端主机".to_owned()),
        );
    }

    render_local_workspace_tree(
        cx,
        ctl,
        &theme,
        ui_font,
        code_font,
        local_ws_name,
        local_ws_path,
    )
}

#[allow(clippy::too_many_arguments)]
fn render_local_workspace_tree(
    cx: FeatureCtx,
    ctl: Rc<WorkspaceController>,
    theme: &NshTheme,
    ui_font: Points,
    code_font: Points,
    ws_name: Option<String>,
    ws_path: Option<String>,
) -> AnyElement {
    let hover_bg = theme.hover;
    let Some(root_path) = ws_path.filter(|p| !p.trim().is_empty()) else {
        return view()
            .test_id("workspace-tree-no-workspace")
            .flex_1()
            .p(px(16.))
            .child(
                text("尚未选择本地工作区目录")
                    .text_size(ui_font)
                    .text_color(theme.text_muted),
            )
            .into_element();
    };

    ctl.ensure_local_tree_root_loaded(&root_path);

    let show_ignored = ctl.show_ignored_files.get();
    let preview_doc = ctl.local_preview.borrow().clone();
    let preview_err = ctl.local_preview_error.borrow().clone();
    let root_err = ctl.local_tree_error.borrow().clone();
    let selected_path = ctl.selected_tree_path.borrow().clone();
    let (rows, root_truncated, root_skipped_ignored) = {
        let loaded = ctl.loaded_dirs.borrow();
        let expanded = ctl.expanded_dirs.borrow();
        let loading = ctl.loading_dirs.borrow();
        let (trunc, skipped) = loaded
            .get("")
            .map(|l| (l.truncated, l.skipped_ignored_dirs))
            .unwrap_or((false, 0));
        (
            collect_visible_local_tree_rows(&loaded, &expanded, &loading),
            trunc,
            skipped,
        )
    };

    if let Some(doc) = preview_doc {
        return render_file_preview_pane(cx, ctl, theme, ui_font, code_font, doc, false);
    }

    let ctl_ign = Rc::clone(&ctl);
    let root_ign = root_path.clone();
    let ctl_ref = Rc::clone(&ctl);
    let root_ref = root_path.clone();

    let toolbar = view()
        .test_id("workspace-local-tree-toolbar")
        .w_full()
        .px(px(12.))
        .py(px(8.))
        .border_b_1()
        .border_color(theme.line)
        .flex_shrink_0()
        .flex()
        .flex_row()
        .items_center()
        .justify_between()
        .gap(px(8.))
        .child(
            view().flex_1().min_w(px(0.)).child(
                text(SharedString::from(
                    ws_name.unwrap_or_else(|| root_path.clone()),
                ))
                .text_size(ui_font)
                .font_weight(FontWeight::MEDIUM)
                .text_color(theme.text)
                .truncate(),
            ),
        )
        .child(
            view()
                .flex_shrink_0()
                .flex()
                .flex_row()
                .items_center()
                .gap(px(6.))
                .child(with_neutral_focus(
                    view()
                        .test_id("btn-tree-toggle-ignored")
                        .px(px(8.))
                        .py(px(4.))
                        .rounded(theme.r_control)
                        .bg(if show_ignored {
                            theme.accent_soft
                        } else {
                            theme.inset
                        })
                        .border_1()
                        .border_color(if show_ignored {
                            theme.brand
                        } else {
                            theme.line
                        })
                        .cursor_pointer()
                        .hover(move |s| s.bg(hover_bg))
                        .on_press(move || ctl_ign.toggle_show_ignored(&root_ign))
                        .child(
                            text(if show_ignored {
                                "隐藏忽略"
                            } else {
                                "显示忽略"
                            })
                            .text_size(ui_font)
                            .text_color(if show_ignored {
                                theme.brand
                            } else {
                                theme.text_muted
                            }),
                        ),
                    theme,
                ))
                .child(with_neutral_focus(
                    view()
                        .test_id("btn-tree-refresh")
                        .px(px(8.))
                        .py(px(4.))
                        .rounded(theme.r_control)
                        .bg(theme.raised)
                        .border_1()
                        .border_color(theme.line_strong)
                        .cursor_pointer()
                        .hover(move |s| s.bg(hover_bg))
                        .on_press(move || ctl_ref.refresh_local_tree(&root_ref))
                        .child(text("刷新").text_size(ui_font).text_color(theme.text)),
                    theme,
                )),
        );

    let mut list = scroll()
        .test_id("workspace-local-tree-scroll")
        .flex_1()
        .min_h(px(0.))
        .w_full()
        .p(px(10.))
        .flex()
        .flex_col()
        .gap(px(4.));

    if root_truncated || (!show_ignored && root_skipped_ignored > 0) {
        let mut hints = Vec::new();
        if root_truncated {
            hints.push("根目录条目较多已截断展示".to_owned());
        }
        if !show_ignored && root_skipped_ignored > 0 {
            hints.push(format!("已默认隐藏 {root_skipped_ignored} 个忽略目录"));
        }
        list = list.child(
            view()
                .test_id("workspace-local-tree-hint")
                .w_full()
                .px(px(10.))
                .py(px(6.))
                .rounded(theme.r_control)
                .bg(theme.inset)
                .border_1()
                .border_color(theme.line)
                .child(
                    text(SharedString::from(hints.join(" · ")))
                        .text_size(ui_font)
                        .text_color(theme.text_muted),
                ),
        );
    }

    if let Some(err) = root_err.or(preview_err) {
        list = list.child(
            view()
                .test_id("workspace-local-tree-error")
                .w_full()
                .p(px(10.))
                .rounded(theme.r_control)
                .bg(theme.inset)
                .border_1()
                .border_color(theme.bad.opacity(0.4))
                .child(
                    text(SharedString::from(err))
                        .text_size(ui_font)
                        .text_color(theme.bad)
                        .whitespace_normal(),
                ),
        );
    }

    if rows.is_empty() {
        list = list.child(
            view().w_full().py(px(20.)).child(
                text("目录为空或正在读取…")
                    .text_size(ui_font)
                    .text_color(theme.text_muted),
            ),
        );
    } else {
        for (ix, row) in rows.into_iter().enumerate() {
            let indent = (row.depth as f32) * 14.0;
            let is_dir = row.kind == FileTreeNodeKind::Directory;
            let is_sel = selected_path.as_deref() == Some(row.relative_path.as_str());
            let prefix = if is_dir {
                if row.loading {
                    "…"
                } else if row.expanded {
                    "▾ "
                } else {
                    "▸ "
                }
            } else {
                "  "
            };
            let rel_click = row.relative_path.clone();
            let root_click = root_path.clone();
            let ctl_click = Rc::clone(&ctl);
            let cx_click = cx.clone();

            let rel_cite = row.relative_path.clone();
            let cx_cite = cx.clone();

            list = list.child(
                view()
                    .test_id(&format!("local-tree-row-{ix}"))
                    .w_full()
                    .pl(px(8.0 + indent))
                    .pr(px(8.))
                    .py(px(5.))
                    .rounded(theme.r_control)
                    .bg(if is_sel {
                        theme.raised
                    } else {
                        theme.panel.opacity(0.0)
                    })
                    .flex()
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .gap(px(6.))
                    .child(with_neutral_focus(
                        view()
                            .flex_1()
                            .min_w(px(0.))
                            .cursor_pointer()
                            .hover(move |s| s.bg(hover_bg))
                            .on_press(move || {
                                if is_dir {
                                    ctl_click.toggle_local_dir(&root_click, rel_click.clone());
                                } else {
                                    ctl_click.open_local_file_preview(&cx_click, rel_click.clone());
                                }
                            })
                            .child(
                                text(SharedString::from(format!("{prefix}{}", row.name)))
                                    .text_size(ui_font)
                                    .font_weight(if is_dir {
                                        FontWeight::MEDIUM
                                    } else {
                                        FontWeight::NORMAL
                                    })
                                    .text_color(theme.text)
                                    .truncate(),
                            ),
                        theme,
                    ))
                    .when(!is_dir, |r| {
                        r.child(
                            view()
                                .flex_shrink_0()
                                .flex()
                                .flex_row()
                                .items_center()
                                .gap(px(6.))
                                .when_some(row.size_bytes, |meta_row, sz| {
                                    meta_row.child(
                                        text(SharedString::from(format_file_size_label(sz)))
                                            .text_size(ui_font)
                                            .text_color(theme.text_faint),
                                    )
                                })
                                .child(with_neutral_focus(
                                    view()
                                        .test_id(&format!("btn-tree-cite-{ix}"))
                                        .px(px(6.))
                                        .py(px(2.))
                                        .rounded(theme.r_chip)
                                        .bg(theme.inset)
                                        .cursor_pointer()
                                        .hover(move |s| s.bg(hover_bg))
                                        .on_press(move || {
                                            insert_file_mention_via_intent(&cx_cite, &rel_cite);
                                        })
                                        .child(
                                            text("@").text_size(ui_font).text_color(theme.brand),
                                        ),
                                    theme,
                                )),
                        )
                    }),
            );
        }
    }

    view()
        .test_id("workspace-local-tree")
        .size_full()
        .flex()
        .flex_col()
        .overflow_hidden()
        .child(toolbar)
        .child(list)
        .into_element()
}

#[allow(clippy::too_many_arguments)]
fn render_remote_workspace_tree(
    cx: FeatureCtx,
    ctl: Rc<WorkspaceController>,
    theme: &NshTheme,
    ui_font: Points,
    code_font: Points,
    host_id: String,
    shared_workspace_id: String,
    host_label: String,
) -> AnyElement {
    let hover_bg = theme.hover;

    // Enforce strict `(host_id, shared_workspace_id)` scope isolation & permission gate.
    let allow_read_files = {
        let model = cx.store.model.borrow();
        model
            .remote_capabilities_for(&host_id, Some(&shared_workspace_id))
            .is_none_or(|caps| caps.capabilities.allow_read_files)
    };
    {
        let mut rb = ctl.remote_files.borrow_mut();
        let _ = rb.sync_scope(Some((host_id.clone(), shared_workspace_id.clone())));
        if !allow_read_files {
            rb.permission_denied = true;
            rb.dir_error = Some(REMOTE_FILES_PERMISSION_DENIED_MESSAGE.to_owned());
            rb.loaded_dirs.clear();
            rb.clear_preview();
        }
    }

    // P1-9: trigger root directory load ONLY when not denied, no prior dir_error, not yet cached,
    // and not currently loading (prevents infinite retry loops on non-403 RPC errors; user clicks
    // "刷新" to explicitly clear `dir_error` and retry).
    let need_root_load = {
        let rb = ctl.remote_files.borrow();
        !rb.permission_denied
            && rb.dir_error.is_none()
            && !rb.loaded_dirs.contains_key("")
            && rb.loading_dir.is_none()
    };
    if need_root_load {
        ctl.load_remote_dir(
            &cx,
            host_id.clone(),
            shared_workspace_id.clone(),
            String::new(),
        );
    }

    let snapshot = ctl.remote_files.borrow().clone();

    if let Some(meta) = snapshot.preview_file {
        let doc = FilePreviewDocument::from_remote_preview(
            meta.relative_path,
            meta.content,
            meta.total_bytes,
            meta.truncated,
            meta.is_binary,
        );
        return render_file_preview_pane(cx, ctl, theme, ui_font, code_font, doc, true);
    }

    let parent_opt = snapshot.parent_dir();
    let ctl_up = Rc::clone(&ctl);
    let cx_up = cx.clone();
    let h_up = host_id.clone();
    let sw_up = shared_workspace_id.clone();

    let ctl_ref = Rc::clone(&ctl);
    let cx_ref = cx.clone();
    let h_ref = host_id.clone();
    let sw_ref = shared_workspace_id.clone();
    let cur_dir_ref = snapshot.current_dir.clone();

    let header = view()
        .test_id("workspace-remote-tree-toolbar")
        .w_full()
        .px(px(12.))
        .py(px(8.))
        .border_b_1()
        .border_color(theme.line)
        .flex_shrink_0()
        .flex()
        .flex_row()
        .items_center()
        .justify_between()
        .gap(px(8.))
        .child(
            view().flex_1().min_w(px(0.)).child(
                text(SharedString::from(format!(
                    "{host_label} / {}",
                    if snapshot.current_dir.is_empty() {
                        shared_workspace_id.as_str()
                    } else {
                        snapshot.current_dir.as_str()
                    }
                )))
                .text_size(ui_font)
                .font_weight(FontWeight::MEDIUM)
                .text_color(theme.text)
                .truncate(),
            ),
        )
        .child(
            view()
                .flex_shrink_0()
                .flex()
                .flex_row()
                .items_center()
                .gap(px(6.))
                .when_some(parent_opt, |row, parent| {
                    row.child(with_neutral_focus(
                        view()
                            .test_id("btn-remote-tree-up")
                            .px(px(8.))
                            .py(px(4.))
                            .rounded(theme.r_control)
                            .bg(theme.inset)
                            .border_1()
                            .border_color(theme.line)
                            .cursor_pointer()
                            .hover(move |s| s.bg(hover_bg))
                            .on_press(move || {
                                ctl_up.load_remote_dir(
                                    &cx_up,
                                    h_up.clone(),
                                    sw_up.clone(),
                                    parent.clone(),
                                );
                            })
                            .child(text("上级").text_size(ui_font).text_color(theme.text_muted)),
                        theme,
                    ))
                })
                .child(with_neutral_focus(
                    view()
                        .test_id("btn-remote-tree-refresh")
                        .px(px(8.))
                        .py(px(4.))
                        .rounded(theme.r_control)
                        .bg(theme.raised)
                        .border_1()
                        .border_color(theme.line_strong)
                        .cursor_pointer()
                        .hover(move |s| s.bg(hover_bg))
                        .on_press(move || {
                            ctl_ref.refresh_remote_dir(
                                &cx_ref,
                                h_ref.clone(),
                                sw_ref.clone(),
                                cur_dir_ref.clone(),
                            );
                        })
                        .child(text("刷新").text_size(ui_font).text_color(theme.text)),
                    theme,
                )),
        );

    let mut list = scroll()
        .test_id("workspace-remote-tree-scroll")
        .flex_1()
        .min_h(px(0.))
        .w_full()
        .p(px(10.))
        .flex()
        .flex_col()
        .gap(px(6.));

    if snapshot.permission_denied {
        list = list.child(
            view()
                .test_id("workspace-remote-tree-denied")
                .w_full()
                .p(px(12.))
                .rounded(theme.r_shell)
                .bg(theme.inset)
                .border_1()
                .border_color(theme.bad.opacity(0.45))
                .child(
                    text(REMOTE_FILES_PERMISSION_DENIED_MESSAGE)
                        .text_size(ui_font)
                        .text_color(theme.bad)
                        .whitespace_normal(),
                ),
        );
    } else if let Some(err) = snapshot
        .dir_error
        .as_deref()
        .or(snapshot.preview_error.as_deref())
    {
        list = list.child(
            view()
                .test_id("workspace-remote-tree-error")
                .w_full()
                .p(px(12.))
                .rounded(theme.r_control)
                .bg(theme.inset)
                .border_1()
                .border_color(theme.line)
                .child(
                    text(SharedString::from(err.to_owned()))
                        .text_size(ui_font)
                        .text_color(theme.bad)
                        .whitespace_normal(),
                ),
        );
    } else if snapshot.loading_dir.is_some() || snapshot.preview_loading_path.is_some() {
        list = list.child(
            view().w_full().py(px(16.)).child(
                text("正在从远端主机加载只读目录…")
                    .text_size(ui_font)
                    .text_color(theme.text_muted),
            ),
        );
    } else {
        let entries = snapshot.current_entries().to_vec();
        if entries.is_empty() {
            list = list.child(
                view().w_full().py(px(16.)).child(
                    text("当前远端目录为空")
                        .text_size(ui_font)
                        .text_color(theme.text_muted),
                ),
            );
        } else {
            for (ix, entry) in entries.into_iter().enumerate() {
                let is_dir = entry.is_dir;
                let rel = entry.relative_path.clone();
                let ctl_ent = Rc::clone(&ctl);
                let cx_ent = cx.clone();
                let h_ent = host_id.clone();
                let sw_ent = shared_workspace_id.clone();

                list = list.child(with_neutral_focus(
                    view()
                        .test_id(&format!("remote-tree-entry-{ix}"))
                        .w_full()
                        .px(px(10.))
                        .py(px(6.))
                        .rounded(theme.r_control)
                        .bg(theme.raised)
                        .border_1()
                        .border_color(theme.line)
                        .cursor_pointer()
                        .hover(move |s| s.bg(hover_bg))
                        .on_press(move || {
                            if is_dir {
                                ctl_ent.load_remote_dir(
                                    &cx_ent,
                                    h_ent.clone(),
                                    sw_ent.clone(),
                                    rel.clone(),
                                );
                            } else {
                                ctl_ent.open_remote_file(
                                    &cx_ent,
                                    h_ent.clone(),
                                    sw_ent.clone(),
                                    rel.clone(),
                                );
                            }
                        })
                        .flex()
                        .flex_row()
                        .items_center()
                        .justify_between()
                        .gap(px(8.))
                        .child(
                            view().flex_1().min_w(px(0.)).child(
                                text(SharedString::from(format!(
                                    "{}{}",
                                    if is_dir { "▸ " } else { "  " },
                                    entry.name
                                )))
                                .text_size(ui_font)
                                .font_weight(if is_dir {
                                    FontWeight::MEDIUM
                                } else {
                                    FontWeight::NORMAL
                                })
                                .text_color(theme.text)
                                .truncate(),
                            ),
                        )
                        .when_some(entry.size_bytes, |row, sz| {
                            row.child(
                                text(SharedString::from(format_file_size_label(sz)))
                                    .text_size(ui_font)
                                    .text_color(theme.text_faint),
                            )
                        }),
                    theme,
                ));
            }
        }
    }

    view()
        .test_id("workspace-remote-tree")
        .size_full()
        .flex()
        .flex_col()
        .overflow_hidden()
        .child(header)
        .child(list)
        .into_element()
}

fn render_file_preview_pane(
    cx: FeatureCtx,
    ctl: Rc<WorkspaceController>,
    theme: &NshTheme,
    ui_font: Points,
    code_font: Points,
    doc: FilePreviewDocument,
    is_remote: bool,
) -> AnyElement {
    let hover_bg = theme.hover;
    let ctl_close = Rc::clone(&ctl);
    let rel_cite = doc.relative_path.clone();
    let cx_cite = cx.clone();
    let abs_path = (!is_remote && !doc.workspace_root.is_empty()).then(|| {
        if doc.is_workspace_relative {
            PathBuf::from(&doc.workspace_root).join(&doc.relative_path)
        } else {
            PathBuf::from(&doc.relative_path)
        }
    });

    let mut header = view()
        .test_id("workspace-file-preview-header")
        .w_full()
        .px(px(12.))
        .py(px(8.))
        .border_b_1()
        .border_color(theme.line)
        .flex_shrink_0()
        .flex()
        .flex_row()
        .items_center()
        .justify_between()
        .gap(px(8.))
        .child(with_neutral_focus(
            view()
                .test_id("btn-file-preview-back")
                .px(px(8.))
                .py(px(4.))
                .rounded(theme.r_control)
                .cursor_pointer()
                .hover(move |s| s.bg(hover_bg))
                .on_press(move || {
                    if is_remote {
                        ctl_close.close_remote_preview();
                    } else {
                        ctl_close.close_local_preview();
                    }
                })
                .child(
                    text("‹ 目录")
                        .text_size(ui_font)
                        .text_color(theme.text_muted),
                ),
            theme,
        ))
        .child(
            view().flex_1().min_w(px(0.)).child(
                text(SharedString::from(doc.display_name.clone()))
                    .text_size(ui_font)
                    .font_weight(FontWeight::SEMIBOLD)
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
                    text(SharedString::from(doc.badge_label()))
                        .text_size(ui_font)
                        .text_color(theme.text_muted),
                ),
        );

    if doc.is_workspace_relative {
        header = header.child(with_neutral_focus(
            view()
                .test_id("btn-file-preview-cite")
                .px(px(8.))
                .py(px(4.))
                .rounded(theme.r_control)
                .bg(theme.accent_soft)
                .cursor_pointer()
                .hover(move |s| s.bg(hover_bg))
                .on_press(move || insert_file_mention_via_intent(&cx_cite, &rel_cite))
                .child(text("@引用").text_size(ui_font).text_color(theme.brand)),
            theme,
        ));
    }

    if let Some(abs) = abs_path {
        let p_open = abs.clone();
        let cx_open = cx.clone();
        let p_rev = abs;
        let cx_rev = cx.clone();
        header = header
            .child(with_neutral_focus(
                view()
                    .test_id("btn-file-preview-open-os")
                    .px(px(8.))
                    .py(px(4.))
                    .rounded(theme.r_control)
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
                    .test_id("btn-file-preview-reveal-os")
                    .px(px(8.))
                    .py(px(4.))
                    .rounded(theme.r_control)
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

    let mut body = scroll()
        .test_id("workspace-file-preview-scroll")
        .flex_1()
        .min_h(px(0.))
        .w_full()
        .p(px(12.))
        .flex()
        .flex_col()
        .gap(px(8.));

    if doc.truncated {
        body = body.child(
            view()
                .w_full()
                .px(px(10.))
                .py(px(6.))
                .rounded(theme.r_control)
                .bg(theme.inset)
                .border_1()
                .border_color(theme.line)
                .child(
                    text(SharedString::from(format!(
                        "只读预览已按 512 KiB 上限截断（原文件 {}）",
                        format_file_size_label(doc.total_bytes)
                    )))
                    .text_size(ui_font)
                    .text_color(theme.text_muted),
                ),
        );
    }

    match doc.content {
        FilePreviewContent::Binary { reason } => {
            body = body.child(
                view()
                    .test_id("workspace-file-preview-binary")
                    .w_full()
                    .p(px(12.))
                    .rounded(theme.r_shell)
                    .bg(theme.inset)
                    .border_1()
                    .border_color(theme.line)
                    .child(
                        text(SharedString::from(reason))
                            .text_size(ui_font)
                            .text_color(theme.text_muted)
                            .whitespace_normal(),
                    ),
            );
        }
        FilePreviewContent::Markdown { raw_markdown } => {
            body = body.child(
                view()
                    .test_id("workspace-file-preview-markdown")
                    .w_full()
                    .p(px(10.))
                    .rounded(theme.r_control)
                    .bg(theme.inset)
                    .border_1()
                    .border_color(theme.line)
                    .child(
                        text(SharedString::from(raw_markdown))
                            .text_size(ui_font)
                            .text_color(theme.text)
                            .whitespace_normal(),
                    ),
            );
        }
        FilePreviewContent::Code { raw_code, .. }
        | FilePreviewContent::PlainText {
            raw_text: raw_code, ..
        } => {
            let total_lines = raw_code.lines().count();
            if total_lines > 600 {
                body = body.child(
                    view()
                        .test_id("workspace-file-preview-line-truncation")
                        .w_full()
                        .px(px(10.))
                        .py(px(6.))
                        .rounded(theme.r_control)
                        .bg(theme.inset)
                        .border_1()
                        .border_color(theme.line)
                        .child(
                            text(SharedString::from(format!(
                                "预览已按行数上限截断：显示前 600 / 共 {total_lines} 行"
                            )))
                            .text_size(ui_font)
                            .text_color(theme.text_muted),
                        ),
                );
            }
            let mut lines_col = view()
                .test_id("workspace-file-preview-code")
                .w_full()
                .p(px(8.))
                .rounded(theme.r_control)
                .bg(theme.inset)
                .border_1()
                .border_color(theme.line)
                .flex()
                .flex_col();
            for (ix, line) in raw_code.lines().take(600).enumerate() {
                let display_line = if line.is_empty() { " " } else { line };
                lines_col = lines_col.child(
                    view()
                        .w_full()
                        .flex()
                        .flex_row()
                        .items_start()
                        .gap(px(8.))
                        .child(
                            view().w(px(36.)).flex_shrink_0().child(
                                text(SharedString::from(format!("{:>4}", ix + 1)))
                                    .font_family(theme.fonts.mono_stack.clone())
                                    .text_size(code_font)
                                    .text_color(theme.text_ghost),
                            ),
                        )
                        .child(
                            view().flex_1().min_w(px(0.)).child(
                                text(SharedString::from(display_line.to_owned()))
                                    .font_family(theme.fonts.mono_stack.clone())
                                    .text_size(code_font)
                                    .text_color(theme.text)
                                    .whitespace_normal(),
                            ),
                        ),
                );
            }
            body = body.child(lines_col);
        }
    }

    view()
        .test_id("workspace-file-preview")
        .size_full()
        .flex()
        .flex_col()
        .overflow_hidden()
        .child(header)
        .child(body)
        .into_element()
}

/// Inserts `@relative_path` into the active composer draft strictly through `UiIntent::MutateDraft`.
pub fn insert_file_mention_via_intent(cx: &FeatureCtx, relative_path: &str) {
    let token = format_file_mention_token(relative_path);
    if token.trim().is_empty() {
        return;
    }
    let next_text = {
        let model = cx.store.model.borrow();
        let active_key = model.active_composer_draft_key();
        let cur = model.draft_for(active_key.as_deref());
        if cur.is_empty() || cur.ends_with(char::is_whitespace) {
            format!("{cur}{token}")
        } else {
            format!("{cur} {token}")
        }
    };
    cx.dispatch(UiIntent::MutateDraft {
        target_owner: None,
        expected_version: None,
        mutation: DraftMutation::SetText(next_text),
    });
}

/// Dispatches `UiCommand::LoadRemoteWorkspaceDir` through the centralized `UiIntent` bus.
pub fn dispatch_load_remote_dir(
    cx: &FeatureCtx,
    host_id: String,
    shared_workspace_id: String,
    relative_path: String,
) {
    cx.dispatch(UiIntent::DispatchCore(Box::new(
        UiCommand::LoadRemoteWorkspaceDir {
            host_id,
            shared_workspace_id,
            relative_path: (!relative_path.is_empty()).then_some(relative_path),
        },
    )));
}

/// Dispatches `UiCommand::ReadRemoteWorkspaceFile` through the centralized `UiIntent` bus.
pub fn dispatch_read_remote_file(
    cx: &FeatureCtx,
    host_id: String,
    shared_workspace_id: String,
    relative_path: String,
) {
    cx.dispatch(UiIntent::DispatchCore(Box::new(
        UiCommand::ReadRemoteWorkspaceFile {
            host_id,
            shared_workspace_id,
            relative_path,
        },
    )));
}
