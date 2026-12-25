//! Sidebar blocking modals: local thread rename modal & cascading archive secondary confirmation
//! (`WO-007`, `WO-206`).
//!
//! Reads authoritative recursive descendant counts from `store.transient.thread_descendant_counts`
//! (subscribing to `signals.transient_rev`) and synchronizes `store.overlays` + `signals.overlay_rev`.

use std::rc::Rc;

use nsh_core::element::input;
use nsh_core::prelude::*;
use workbench_core::command::UiCommand;

use crate::contracts::{FeatureCtx, UiIntent};
use crate::theme::{MIN_DANGEROUS_HIT_SIZE, NshTheme, with_neutral_focus};

use super::state::{ArchiveThreadConfirmState, RenameThreadModalState, SidebarState};

/// Resolves the authoritative recursive descendant count for the active archive confirmation dialog.
pub fn resolve_archive_descendant_count(
    store: &crate::store::UiStore,
    confirm: &ArchiveThreadConfirmState,
) -> usize {
    store
        .transient
        .borrow()
        .thread_descendant_counts
        .get(&confirm.thread_id)
        .copied()
        .unwrap_or(confirm.fallback_descendant_count)
}

/// Validates and submits a rename modal draft; returns `true` if a non-empty changed title was
/// dispatched to Core via `UiCommand::RenameThread`.
pub fn submit_rename_modal(cx: &FeatureCtx, state: &SidebarState) -> bool {
    let Some(modal) = state.rename_modal.get_untracked() else {
        return false;
    };
    let trimmed = modal.draft_title.trim().to_owned();
    if trimmed.is_empty() {
        return false;
    }
    if trimmed != modal.original_title.trim() {
        cx.dispatch(UiIntent::DispatchCore(Box::new(UiCommand::RenameThread {
            thread_id: modal.thread_id,
            title: trimmed,
        })));
    }
    state.close_rename_modal(&cx.store);
    true
}

/// Confirms cascading archive for the active confirmation modal, dispatching `UiCommand::ArchiveThread`.
pub fn confirm_archive_modal(cx: &FeatureCtx, state: &SidebarState) -> bool {
    let Some(confirm) = state.archive_confirm.get_untracked() else {
        return false;
    };
    cx.dispatch(UiIntent::DispatchCore(Box::new(UiCommand::ArchiveThread {
        thread_id: confirm.thread_id,
    })));
    state.close_archive_confirm(&cx.store);
    true
}

/// Renders whichever sidebar modal (rename or cascade archive confirmation) is currently open.
pub fn render_active_sidebar_modals(
    cx: &FeatureCtx,
    state: &Rc<SidebarState>,
    theme: &NshTheme,
) -> Option<AnyElement> {
    if let Some(modal) = state.rename_modal.get() {
        return Some(render_rename_modal(cx, state, theme, modal));
    }
    if let Some(confirm) = state.archive_confirm.get() {
        let _ = cx.store.signals.transient_rev.get();
        let desc_count = resolve_archive_descendant_count(&cx.store, &confirm);
        return Some(render_archive_confirm_modal(
            cx, state, theme, confirm, desc_count,
        ));
    }
    None
}

fn render_rename_modal(
    cx: &FeatureCtx,
    state: &Rc<SidebarState>,
    theme: &NshTheme,
    modal: RenameThreadModalState,
) -> AnyElement {
    let ui_font = px(theme.typo.ui_sm_size.max(15.));
    let hover_bg = theme.hover;
    let r_control = theme.r_control;

    let state_bg = Rc::clone(state);
    let store_bg = Rc::clone(&cx.store);

    let state_change = Rc::clone(state);
    let state_submit = Rc::clone(state);
    let cx_submit = cx.clone();
    let state_esc = Rc::clone(state);
    let store_esc = Rc::clone(&cx.store);

    let state_cancel = Rc::clone(state);
    let store_cancel = Rc::clone(&cx.store);

    let state_ok = Rc::clone(state);
    let cx_ok = cx.clone();

    let draft_val = modal.draft_title.clone();
    let can_save = !draft_val.trim().is_empty();

    let title_input = input()
        .test_id("sidebar-rename-input")
        .w_full()
        .h(px(36.))
        .px(px(10.))
        .rounded(r_control)
        .bg(theme.inset)
        .border_1()
        .border_color(theme.line_strong)
        .text_size(ui_font)
        .text_color(theme.text)
        .placeholder("输入新的会话标题…")
        .placeholder_color(theme.text_faint)
        .auto_focus(true)
        .select_text_on_focus(true)
        .value(draft_val)
        .on_change(move |next: &str| {
            if let Some(mut cur) = state_change.rename_modal.get_untracked() {
                cur.draft_title = next.to_owned();
                state_change.rename_modal.set(Some(cur));
            }
        })
        .on_submit(move |_: &str| {
            let _ = submit_rename_modal(&cx_submit, &state_submit);
        })
        .on_key_press(move |key: &str| {
            if key == "Escape" {
                state_esc.close_rename_modal(&store_esc);
            }
        });

    view()
        .test_id("sidebar-rename-modal-layer")
        .absolute()
        .top(px(0.))
        .bottom(px(0.))
        .left(px(0.))
        .right(px(0.))
        .flex()
        .items_center()
        .justify_center()
        .child(
            view()
                .test_id("sidebar-rename-modal-backdrop")
                .absolute()
                .top(px(0.))
                .bottom(px(0.))
                .left(px(0.))
                .right(px(0.))
                .bg(theme.scrim)
                .on_press(move || {
                    state_bg.close_rename_modal(&store_bg);
                }),
        )
        .child(
            view()
                .test_id("sidebar-rename-modal-card")
                .w(px(236.))
                .p(px(14.))
                .rounded(theme.r_shell)
                .bg(theme.floating)
                .border_1()
                .border_color(theme.line_strong)
                .shadow(theme.sh_overlay.clone())
                .flex()
                .flex_col()
                .gap(px(10.))
                .child(
                    text("重命名会话")
                        .text_size(ui_font)
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(theme.text),
                )
                .child(title_input)
                .child(
                    view()
                        .w_full()
                        .flex()
                        .flex_row()
                        .items_center()
                        .justify_end()
                        .gap(px(8.))
                        .child(with_neutral_focus(
                            view()
                                .test_id("sidebar-rename-cancel")
                                .h(px(32.))
                                .px(px(12.))
                                .rounded(r_control)
                                .border_1()
                                .border_color(theme.line)
                                .cursor_pointer()
                                .hover(move |s| s.bg(hover_bg))
                                .on_press(move || {
                                    state_cancel.close_rename_modal(&store_cancel);
                                })
                                .flex()
                                .items_center()
                                .child(
                                    text("取消").text_size(ui_font).text_color(theme.text_muted),
                                ),
                            theme,
                        ))
                        .child(with_neutral_focus(
                            view()
                                .test_id("sidebar-rename-confirm")
                                .h(px(32.))
                                .px(px(12.))
                                .rounded(r_control)
                                .bg(if can_save { theme.brand } else { theme.inset })
                                .cursor_pointer()
                                .on_press(move || {
                                    let _ = submit_rename_modal(&cx_ok, &state_ok);
                                })
                                .flex()
                                .items_center()
                                .child(
                                    text("保存")
                                        .text_size(ui_font)
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(if can_save {
                                            theme.brand_fg
                                        } else {
                                            theme.text_faint
                                        }),
                                ),
                            theme,
                        )),
                ),
        )
        .into_element()
}

fn render_archive_confirm_modal(
    cx: &FeatureCtx,
    state: &Rc<SidebarState>,
    theme: &NshTheme,
    confirm: ArchiveThreadConfirmState,
    descendant_count: usize,
) -> AnyElement {
    let ui_font = px(theme.typo.ui_sm_size.max(15.));
    let hover_bg = theme.hover;
    let r_control = theme.r_control;
    let min_hit = px(MIN_DANGEROUS_HIT_SIZE.max(32.0));

    let state_bg = Rc::clone(state);
    let store_bg = Rc::clone(&cx.store);

    let state_cancel = Rc::clone(state);
    let store_cancel = Rc::clone(&cx.store);

    let state_ok = Rc::clone(state);
    let cx_ok = cx.clone();

    let body_msg = if descendant_count > 0 {
        format!(
            "确定归档「{}」吗？将同时级联归档 {} 个子孙会话（可在「设置 → 已归档」中恢复）。",
            confirm.title, descendant_count
        )
    } else {
        format!(
            "确定归档「{}」吗？归档后可在「设置 → 已归档」中查看或恢复。",
            confirm.title
        )
    };

    view()
        .test_id("sidebar-archive-confirm-layer")
        .absolute()
        .top(px(0.))
        .bottom(px(0.))
        .left(px(0.))
        .right(px(0.))
        .flex()
        .items_center()
        .justify_center()
        .child(
            view()
                .test_id("sidebar-archive-confirm-backdrop")
                .absolute()
                .top(px(0.))
                .bottom(px(0.))
                .left(px(0.))
                .right(px(0.))
                .bg(theme.scrim)
                .on_press(move || {
                    state_bg.close_archive_confirm(&store_bg);
                }),
        )
        .child(
            view()
                .test_id("sidebar-archive-confirm-card")
                .w(px(236.))
                .p(px(14.))
                .rounded(theme.r_shell)
                .bg(theme.floating)
                .border_1()
                .border_color(theme.bad.opacity(0.45))
                .shadow(theme.sh_overlay.clone())
                .flex()
                .flex_col()
                .gap(px(10.))
                .child(
                    text("确认归档会话")
                        .text_size(ui_font)
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(theme.bad_ink),
                )
                .child(
                    text(SharedString::from(body_msg))
                        .text_size(ui_font)
                        .text_color(theme.text_muted),
                )
                .child(
                    view()
                        .w_full()
                        .flex()
                        .flex_row()
                        .items_center()
                        .justify_end()
                        .gap(px(8.))
                        .child(with_neutral_focus(
                            view()
                                .test_id("sidebar-archive-cancel")
                                .min_h(min_hit)
                                .px(px(12.))
                                .rounded(r_control)
                                .border_1()
                                .border_color(theme.line)
                                .cursor_pointer()
                                .hover(move |s| s.bg(hover_bg))
                                .on_press(move || {
                                    state_cancel.close_archive_confirm(&store_cancel);
                                })
                                .flex()
                                .items_center()
                                .child(
                                    text("取消").text_size(ui_font).text_color(theme.text_muted),
                                ),
                            theme,
                        ))
                        .child(with_neutral_focus(
                            view()
                                .test_id("sidebar-archive-confirm-btn")
                                .min_h(min_hit)
                                .px(px(12.))
                                .rounded(r_control)
                                .bg(theme.bad)
                                .cursor_pointer()
                                .on_press(move || {
                                    let _ = confirm_archive_modal(&cx_ok, &state_ok);
                                })
                                .flex()
                                .items_center()
                                .child(
                                    text("确认归档")
                                        .text_size(ui_font)
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(theme.brand_fg),
                                ),
                            theme,
                        )),
                ),
        )
        .into_element()
}
