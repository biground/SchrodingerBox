//! `@` quick-mention autocomplete overlay for workspace files, historical threads, and pinned
//! messages (`WO-208`, `V3-15`).
//!
//! - 100% IME-safe: never intercepts keyboard navigation while `composing == true`.
//! - Workspace file scanning collects strictly relative paths (never reading or embedding contents).
//! - Selecting a file inserts `@rel/path ` via `UiIntent::MutateDraft::SetText`;
//!   selecting a historical thread removes `@query` and dispatches `UiIntent::AttachReference`;
//!   selecting a pinned message inserts `@msg:<short>#<seq> ` and attaches a pinned `ThreadReference`.
//! - Synchronizes `store.overlays.mention_menu_open` + `signals.overlay_rev`.

use std::path::Path;
use std::rc::Rc;

use nsh_core::prelude::*;
use workbench_core::model::{
    DEFAULT_MAX_WORKSPACE_SCAN_FILES, MentionMenuItem, MentionMenuProjection,
    MentionThreadCandidate, MentionTriggerMatch, ThreadReference, detect_mention_trigger,
    format_file_mention_token, remove_mention_trigger, replace_mention_trigger,
    sanitize_reference_short_label, scan_workspace_files,
};
use workbench_core::theme::SignalPriority;

use crate::contracts::{DraftMutation, DraftTarget, FeatureCtx, UiIntent};
use crate::store::UiStore;
use crate::theme::NshTheme;

use super::popovers::clamp_composer_popover_list_max_height;
use super::slash::utf16_offset_to_utf8_byte;
use super::state::ComposerRuntime;

/// Mutable state for the `@` autocomplete overlay.
#[derive(Debug, Clone, Default)]
pub struct MentionOverlayState {
    pub open: bool,
    pub trigger: Option<MentionTriggerMatch>,
    pub projection: MentionMenuProjection,
    pub selected_index: usize,
    pub workspace_files: Vec<String>,
    pub workspace_files_root: Option<String>,
    pub files_truncated: bool,
    pub is_scanning_files: bool,
    pub dismissed_for_text: Option<String>,
}

/// Collects local & paired remote historical thread candidates from `WorkbenchStore`.
pub fn collect_mention_thread_candidates(store: &UiStore) -> Vec<MentionThreadCandidate> {
    let model = store.model.borrow();
    let active_ws_id = model
        .active_thread_workspace()
        .map(|w| w.id.as_str())
        .unwrap_or(model.active_workspace_id.as_str());
    let active_local_id = model.active_thread_id.as_deref();
    let mut out = Vec::new();

    for t in &model.threads {
        if active_local_id == Some(t.id.as_str()) {
            continue;
        }
        out.push(MentionThreadCandidate {
            reference: ThreadReference::local(t.id.clone(), t.title.clone(), t.harness),
            workspace_id: t.workspace_id.clone(),
            host_display_name: None,
            updated_label: t.updated_label.clone(),
            updated_at_ms: t.updated_at_ms,
            is_current_workspace: t.workspace_id == active_ws_id,
        });
    }

    for (host_id, host_state) in &model.remote_host_states {
        let host_label = model
            .paired_peers
            .iter()
            .find(|p| p.host_id == *host_id)
            .map(|p| p.display_name.clone());
        for rt in &host_state.threads {
            out.push(MentionThreadCandidate {
                reference: ThreadReference::remote(
                    host_id.clone(),
                    rt.thread_id.clone(),
                    rt.title.clone(),
                    rt.harness,
                ),
                workspace_id: rt.shared_workspace_id.clone(),
                host_display_name: host_label.clone(),
                updated_label: rt.updated_label.clone(),
                updated_at_ms: rt.updated_at_ms,
                is_current_workspace: false,
            });
        }
    }

    out
}

/// Refreshes the cached workspace file scan for `workspace_root` (strictly paths, zero content).
pub fn refresh_workspace_files_cache(runtime: &ComposerRuntime, workspace_root: Option<&str>) {
    let Some(root_str) = workspace_root.map(str::trim).filter(|s| !s.is_empty()) else {
        let mut st = runtime.state.borrow_mut();
        st.mention_overlay.workspace_files.clear();
        st.mention_overlay.workspace_files_root = None;
        st.mention_overlay.files_truncated = false;
        return;
    };
    if runtime
        .state
        .borrow()
        .mention_overlay
        .workspace_files_root
        .as_deref()
        == Some(root_str)
    {
        return;
    }
    let scan = scan_workspace_files(Path::new(root_str), DEFAULT_MAX_WORKSPACE_SCAN_FILES);
    let mut st = runtime.state.borrow_mut();
    st.mention_overlay.workspace_files = scan.files;
    st.mention_overlay.workspace_files_root = Some(root_str.to_owned());
    st.mention_overlay.files_truncated = scan.truncated;
    st.mention_overlay.is_scanning_files = false;
}

/// Recomputes the `@` autocomplete overlay visibility & fuzzy-filtered projection.
pub fn update_mention_trigger_from_draft(
    store: &UiStore,
    runtime: &ComposerRuntime,
    text: &str,
    cursor_utf16: u32,
) {
    if runtime.state.borrow().composing {
        close_mention_menu(store, runtime);
        return;
    }

    let cursor_byte = utf16_offset_to_utf8_byte(text, cursor_utf16);
    let Some(trigger) = detect_mention_trigger(text, cursor_byte) else {
        close_mention_menu(store, runtime);
        return;
    };

    if runtime
        .state
        .borrow()
        .mention_overlay
        .dismissed_for_text
        .as_deref()
        == Some(text)
    {
        return;
    }

    let (workspace_root, pinned_candidates) = {
        let model = store.model.borrow();
        let root = if model.is_remote_composer_target() {
            None
        } else {
            model
                .active_thread_workspace()
                .or_else(|| model.active_workspace())
                .map(|w| w.path.clone())
        };
        (root, model.mention_pinned_messages.clone())
    };
    refresh_workspace_files_cache(runtime, workspace_root.as_deref());

    let thread_candidates = collect_mention_thread_candidates(store);
    let (files, scanning, truncated) = {
        let st = runtime.state.borrow();
        (
            st.mention_overlay.workspace_files.clone(),
            st.mention_overlay.is_scanning_files,
            st.mention_overlay.files_truncated,
        )
    };

    let projection = MentionMenuProjection::build(
        &trigger.query,
        &files,
        scanning,
        truncated,
        &thread_candidates,
        &pinned_candidates,
    );
    let item_count = projection.selectable_items().len();

    {
        let mut st = runtime.state.borrow_mut();
        st.mention_overlay.open = true;
        st.mention_overlay.trigger = Some(trigger);
        st.mention_overlay.projection = projection;
        st.mention_overlay.selected_index = if item_count == 0 {
            0
        } else {
            st.mention_overlay.selected_index.min(item_count - 1)
        };
        st.mention_overlay.dismissed_for_text = None;
        st.slash_overlay.open = false;
        st.open_popover = None;
    }
    runtime.bump_overlay_local(store);
}

/// Closes the `@` overlay and synchronizes `store.overlays`.
pub fn close_mention_menu(store: &UiStore, runtime: &ComposerRuntime) {
    let was_open = {
        let mut st = runtime.state.borrow_mut();
        let prev = st.mention_overlay.open;
        st.mention_overlay.open = false;
        st.mention_overlay.trigger = None;
        prev
    };
    if was_open {
        runtime.bump_overlay_local(store);
    }
}

/// Moves the selected index inside the `@` overlay (`delta = -1` or `+1`).
pub fn move_mention_selection(store: &UiStore, runtime: &ComposerRuntime, delta: isize) -> bool {
    let mut st = runtime.state.borrow_mut();
    if !st.mention_overlay.open {
        return false;
    }
    let total = st.mention_overlay.projection.selectable_items().len();
    if total == 0 {
        return false;
    }
    let next = (st.mention_overlay.selected_index as isize + delta).rem_euclid(total as isize);
    st.mention_overlay.selected_index = next as usize;
    drop(st);
    runtime.bump_overlay_local(store);
    true
}

/// Accepts the currently selected (or indexed) `@` candidate via single-writer `UiIntent`s.
pub fn accept_mention_item(
    cx: &FeatureCtx,
    runtime: &ComposerRuntime,
    index: Option<usize>,
) -> bool {
    let (item, trigger) = {
        let st = runtime.state.borrow();
        if !st.mention_overlay.open {
            return false;
        }
        let items = st.mention_overlay.projection.selectable_items();
        let idx = index.unwrap_or(st.mention_overlay.selected_index);
        let Some(selected) = items.get(idx).cloned() else {
            return false;
        };
        (selected, st.mention_overlay.trigger.clone())
    };
    let Some(trigger) = trigger else {
        return false;
    };

    let (active_owner, current_text) = {
        let model = cx.store.model.borrow();
        let owner = model.active_composer_draft_key();
        let text = model.draft_for(owner.as_deref()).to_owned();
        (owner, text)
    };
    let target = match active_owner.clone() {
        None => DraftTarget::LocalNewThread,
        Some(owner) => DraftTarget::Thread(owner),
    };
    let target_owner = target.into_target_owner();

    {
        let mut st = runtime.state.borrow_mut();
        st.mention_overlay.open = false;
        st.mention_overlay.trigger = None;
    }

    match item {
        MentionMenuItem::File { relative_path } => {
            let token = format_file_mention_token(&relative_path);
            let (next_text, _) = replace_mention_trigger(&current_text, &trigger, &token);
            cx.dispatch(UiIntent::MutateDraft {
                target_owner,
                expected_version: None,
                mutation: DraftMutation::SetText(next_text),
            });
        }
        MentionMenuItem::Thread(cand) => {
            let (next_text, _) = remove_mention_trigger(&current_text, &trigger);
            cx.dispatch(UiIntent::MutateDraft {
                target_owner: target_owner.clone(),
                expected_version: None,
                mutation: DraftMutation::SetText(next_text),
            });
            cx.dispatch(UiIntent::AttachReference {
                target_thread_id: target_owner,
                reference: cand.reference,
            });
        }
        MentionMenuItem::PinnedMessage(cand) => {
            let anchor = format!("{} ", cand.anchor_token());
            let (next_text, _) = replace_mention_trigger(&current_text, &trigger, &anchor);
            cx.dispatch(UiIntent::MutateDraft {
                target_owner: target_owner.clone(),
                expected_version: None,
                mutation: DraftMutation::SetText(next_text),
            });
            cx.dispatch(UiIntent::AttachReference {
                target_thread_id: target_owner,
                reference: cand.to_pinned_reference(),
            });
        }
    }

    runtime.bump_overlay_local(&cx.store);
    runtime.bump_local();
    true
}

/// Renders the floating `@` mention autocomplete popover above the composer dock (`>= 15px` UI floor).
pub fn render_mention_popover(
    cx: &FeatureCtx,
    runtime: &Rc<ComposerRuntime>,
    theme: &NshTheme,
    viewport_height: f32,
    is_empty_centered: bool,
) -> Option<AnyElement> {
    let (open, proj, selected_idx) = {
        let st = runtime.state.borrow();
        if !st.mention_overlay.open {
            return None;
        }
        (
            st.mention_overlay.open,
            st.mention_overlay.projection.clone(),
            st.mention_overlay.selected_index,
        )
    };
    if !open {
        return None;
    }

    let ui_font = px(theme.typo.ui_sm_size.max(15.));
    let code_font = px(theme.typo.code_size.max(13.));
    let hover_bg = theme.hover;
    let active_bg = theme.active;

    let query = proj.query.as_str();
    let header_title = if query.is_empty() {
        "快捷引用 @（文件 / 历史会话 / 固定消息）".to_owned()
    } else {
        format!("匹配 @{query}")
    };

    let mut running_idx = 0usize;
    let file_rows: Vec<(usize, String)> = proj
        .files
        .iter()
        .cloned()
        .map(|p| {
            let i = running_idx;
            running_idx += 1;
            (i, p)
        })
        .collect();
    let thread_rows: Vec<(usize, MentionThreadCandidate)> = proj
        .threads
        .iter()
        .cloned()
        .map(|c| {
            let i = running_idx;
            running_idx += 1;
            (i, c)
        })
        .collect();
    let pinned_rows: Vec<(usize, workbench_core::model::PinnedMessageCandidate)> = proj
        .pinned_messages
        .iter()
        .cloned()
        .map(|c| {
            let i = running_idx;
            running_idx += 1;
            (i, c)
        })
        .collect();

    let mut list_col = view().p(px(6.)).flex().flex_col().gap(px(4.));

    if !file_rows.is_empty() || proj.is_scanning_files {
        let badge = if proj.is_scanning_files {
            "后台扫描中…"
        } else if proj.files_truncated {
            "仅插路径 · 已设上限"
        } else {
            "仅插相对路径"
        };
        list_col = list_col.child(mention_section_header(
            theme,
            "项目文件",
            badge,
            proj.is_scanning_files,
        ));
        for (idx, rel_path) in file_rows {
            let is_sel = idx == selected_idx;
            let cx_click = cx.clone();
            let rt_click = Rc::clone(runtime);
            list_col = list_col.child(
                view()
                    .test_id(&format!("mention-file-row-{idx}"))
                    .px(px(10.))
                    .py(px(6.))
                    .rounded(theme.r_control)
                    .cursor_pointer()
                    .bg(if is_sel {
                        active_bg
                    } else {
                        Hsla::transparent_black()
                    })
                    .hover(move |s| s.bg(hover_bg))
                    .on_press(move || {
                        let _ = accept_mention_item(&cx_click, &rt_click, Some(idx));
                    })
                    .flex()
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .gap(px(8.))
                    .child(
                        text(SharedString::from(rel_path))
                            .font_family(theme.fonts.mono_stack.clone())
                            .text_size(ui_font)
                            .text_color(theme.text)
                            .truncate(),
                    )
                    .child(
                        text("路径")
                            .text_size(ui_font)
                            .text_color(theme.text_faint)
                            .flex_shrink_0(),
                    ),
            );
        }
    }

    if !thread_rows.is_empty() {
        list_col = list_col.child(mention_section_header(theme, "历史会话", "引用芯片", false));
        for (idx, cand) in thread_rows {
            let is_sel = idx == selected_idx;
            let cx_click = cx.clone();
            let rt_click = Rc::clone(runtime);
            let title = sanitize_reference_short_label(&cand.reference.title);
            let harness_label = cand.reference.harness.label();
            let remote_tag = cand
                .reference
                .host_id
                .as_deref()
                .filter(|_| cand.reference.is_remote())
                .map(|hid| format!("@{}", cand.host_display_name.as_deref().unwrap_or(hid)));
            list_col = list_col.child(
                view()
                    .test_id(&format!("mention-thread-row-{idx}"))
                    .px(px(10.))
                    .py(px(6.))
                    .rounded(theme.r_control)
                    .cursor_pointer()
                    .bg(if is_sel {
                        active_bg
                    } else {
                        Hsla::transparent_black()
                    })
                    .hover(move |s| s.bg(hover_bg))
                    .on_press(move || {
                        let _ = accept_mention_item(&cx_click, &rt_click, Some(idx));
                    })
                    .flex()
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .gap(px(8.))
                    .child(
                        view()
                            .flex_1()
                            .min_w(px(0.))
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap(px(6.))
                            .when_some(remote_tag, |row, tag| {
                                row.child(
                                    text(SharedString::from(tag))
                                        .text_size(ui_font)
                                        .text_color(theme.text_muted),
                                )
                            })
                            .child(
                                text(harness_label)
                                    .text_size(ui_font)
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(theme.text_muted),
                            )
                            .child(
                                text(SharedString::from(title))
                                    .text_size(ui_font)
                                    .text_color(theme.text)
                                    .truncate(),
                            ),
                    )
                    .child(
                        text("芯片")
                            .text_size(ui_font)
                            .text_color(theme.text_faint)
                            .flex_shrink_0(),
                    ),
            );
        }
    }

    if !pinned_rows.is_empty() {
        list_col = list_col.child(mention_section_header(
            theme,
            "固定消息",
            "item_seq 锚点",
            false,
        ));
        for (idx, cand) in pinned_rows {
            let is_sel = idx == selected_idx;
            let cx_click = cx.clone();
            let rt_click = Rc::clone(runtime);
            let seq_tag = format!("#{}", cand.item_seq);
            let title = sanitize_reference_short_label(&cand.thread_title);
            let preview = cand.preview.clone();
            list_col = list_col.child(
                view()
                    .test_id(&format!("mention-pinned-row-{idx}"))
                    .px(px(10.))
                    .py(px(6.))
                    .rounded(theme.r_control)
                    .cursor_pointer()
                    .bg(if is_sel {
                        active_bg
                    } else {
                        Hsla::transparent_black()
                    })
                    .hover(move |s| s.bg(hover_bg))
                    .on_press(move || {
                        let _ = accept_mention_item(&cx_click, &rt_click, Some(idx));
                    })
                    .flex()
                    .flex_col()
                    .gap(px(2.))
                    .child(
                        view()
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap(px(6.))
                            .child(
                                text(SharedString::from(seq_tag))
                                    .font_family(theme.fonts.mono_stack.clone())
                                    .text_size(code_font)
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(theme.text_muted),
                            )
                            .child(
                                text(SharedString::from(format!(
                                    "{} · {title}",
                                    cand.role_label()
                                )))
                                .text_size(ui_font)
                                .text_color(theme.text)
                                .truncate(),
                            ),
                    )
                    .child(
                        text(SharedString::from(preview))
                            .text_size(ui_font)
                            .text_color(theme.text_faint)
                            .truncate(),
                    ),
            );
        }
    }

    if proj.is_empty() && !proj.is_scanning_files {
        list_col = list_col.child(
            view().px(px(10.)).py(px(12.)).child(
                text("未找到匹配文件、历史会话或固定消息 · Esc 关闭")
                    .text_size(ui_font)
                    .text_color(theme.text_muted),
            ),
        );
    }

    Some(
        view()
            .test_id("composer-mention-popover")
            .w_full()
            .mb(px(8.))
            .rounded(theme.r_shell)
            .bg(theme.floating)
            .border_1()
            .border_color(theme.line_strong)
            .shadow(theme.sh_floating.clone())
            .overflow_hidden()
            .flex()
            .flex_col()
            .child(
                view()
                    .px(px(12.))
                    .py(px(8.))
                    .border_b_1()
                    .border_color(theme.line)
                    .flex()
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .gap(px(8.))
                    .child(
                        text(SharedString::from(header_title))
                            .text_size(ui_font)
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(theme.text),
                    )
                    .child(
                        text("↑↓ 选择 · Enter/Tab 确认 · Esc 关闭")
                            .text_size(ui_font)
                            .text_color(theme.text_faint),
                    ),
            )
            .child(
                scroll()
                    .max_h(px(clamp_composer_popover_list_max_height(
                        320.0,
                        viewport_height,
                        is_empty_centered,
                    )))
                    .w_full()
                    .child(list_col),
            )
            .into_element(),
    )
}

fn mention_section_header(
    theme: &NshTheme,
    title: &str,
    badge: &str,
    highlight: bool,
) -> AnyElement {
    let ui_font = px(theme.typo.ui_sm_size.max(15.));
    let sig = theme.signal(SignalPriority::Running);
    view()
        .px(px(8.))
        .pt(px(4.))
        .pb(px(2.))
        .flex()
        .flex_row()
        .items_center()
        .justify_between()
        .child(
            text(SharedString::from(title.to_owned()))
                .text_size(ui_font)
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(theme.text_muted),
        )
        .child(
            view()
                .px(px(6.))
                .h(px(24.))
                .rounded(theme.r_chip)
                .bg(if highlight { sig.bg } else { theme.inset })
                .border_1()
                .border_color(if highlight { sig.border } else { theme.line })
                .flex()
                .items_center()
                .child(
                    text(SharedString::from(badge.to_owned()))
                        .text_size(ui_font)
                        .text_color(if highlight { sig.ink } else { theme.text_faint }),
                ),
        )
        .into_element()
}
