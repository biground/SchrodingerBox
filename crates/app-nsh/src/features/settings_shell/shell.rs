//! Independent Settings Window shell layout, 3-group / 8-section navigation rail,
//! `settings_extra` delegation, confirmation modals, floating Settings Toast, and shared
//! Scheme A precision inspector primitives (`WO-214`).
//!
//! Typography floor invariant:
//! - Every navigation item, label, description, button, switch, and input uses `>= px(15.)`.
//! - Monospace paths, versions, and code samples use `>= px(13.)`.

use std::rc::Rc;

use nsh_core::element::input;
use nsh_core::prelude::*;
use workbench_core::command::UiCommand;
use workbench_core::theme::SignalPriority;

use crate::contracts::{FeatureCtx, SettingsExtraSection, UiIntent, WindowScope};
use crate::theme::{
    MIN_DANGEROUS_HIT_SIZE, NshTheme, TOAST_TOP_OFFSET_DEFAULT_PX, ToastTone,
    combined_preferences_persist_status, current_theme, retry_all_preferences_persistence,
    with_neutral_focus,
};
use crate::window::{SettingsGroup, SettingsSection};

use super::state::{
    SETTINGS_NAV_GROUP_HEADER_HEIGHT, SETTINGS_NAV_GROUP_INNER_GAP, SETTINGS_NAV_GROUP_OUTER_GAP,
    SETTINGS_NAV_ITEM_HEIGHT, SETTINGS_NAV_WIDTH, SettingsConfirmModal, SettingsShellState,
    ensure_settings_state, section_group, section_icon_glyph, section_scope_note, section_subtitle,
    settings_nav_indicator_y,
};
use super::{appearance, archived, background, engines, workspaces};

/// Enforced UI typography floor (`>= 15.0 px`) for every non-code Settings element.
pub fn ui_font_px(theme: &NshTheme) -> Points {
    px(theme.typo.ui_size.max(15.0))
}

/// Page heading typography (`>= 18.0 px`).
pub fn heading_font_px(theme: &NshTheme) -> Points {
    px((theme.typo.ui_size + 3.0).max(18.0))
}

/// Monospace code / path / version typography (`>= 13.0 px`).
pub fn code_font_px(theme: &NshTheme) -> Points {
    px(theme.typo.code_size.max(13.0))
}

/// Mounts the complete independent Settings window tree (`WindowScope::Settings`).
pub fn mount_settings_shell(cx: FeatureCtx) -> AnyElement {
    debug_assert_eq!(cx.window_scope, WindowScope::Settings);
    let settings_cx = cx.with_window_scope(WindowScope::Settings);
    let store = Rc::clone(&settings_cx.store);
    let state = ensure_settings_state(&store);

    // Re-derive drafts from authoritative `UiPreferences` and clear stale transient state on open.
    state.reset_for_window_open(&store);

    // Clear ephemeral modals/toasts/IME flags cleanly when the Settings window unmounts.
    let st_cleanup = Rc::downgrade(&state);
    cleanup(move || {
        if let Some(st) = st_cleanup.upgrade() {
            st.reset_ephemeral_on_close();
        }
    });

    // Idempotently request archived threads once per mount when landing on `Archived`.
    let st_arch = Rc::clone(&state);
    let cx_arch = settings_cx.clone();
    effect(move || {
        if cx_arch.store.signals.settings_section.get() == SettingsSection::Archived
            && st_arch.claim_initial_archived_load()
        {
            cx_arch.dispatch(UiIntent::DispatchCore(Box::new(
                UiCommand::ListArchivedThreads,
            )));
        }
    });

    dynamic(move || {
        let section = store.signals.settings_section.get();
        let _ = store.signals.settings_rev.get();
        let _ = store.signals.theme_mode.get();
        let _ = store.signals.background_host_mode.get();
        let _ = store.preferences.get();
        let _ = state.rev.get();
        let _ = state.updater.rev();
        let theme = current_theme();

        let nav_rail = render_nav_rail(&settings_cx, &state, &theme, section);
        let page_area = render_page_area(&settings_cx, &state, &theme, section);
        let confirm_overlay = render_confirm_modal(&settings_cx, &state, &theme);
        let toast_overlay = render_settings_toast(&state, &theme);

        view()
            .test_id("settings-window-root")
            .relative()
            .size_full()
            .bg(theme.bg)
            .text_color(theme.text)
            .font_family(theme.fonts.ui_stack.clone())
            .flex()
            .flex_row()
            .overflow_hidden()
            .child(nav_rail)
            .child(page_area)
            .when_some(confirm_overlay, |root, modal| root.child(modal))
            .when_some(toast_overlay, |root, toast| root.child(toast))
            .into_element()
    })
    .into_element()
}

fn render_nav_rail(
    cx: &FeatureCtx,
    state: &Rc<SettingsShellState>,
    theme: &NshTheme,
    active_section: SettingsSection,
) -> AnyElement {
    let (ws_count, archived_count, peers_count) = {
        let model = cx.store.model.borrow();
        (
            model.workspaces.len(),
            model.archived_threads.len(),
            model.paired_peers.len(),
        )
    };
    let has_unsaved = state.has_unsaved_edits(&cx.store);
    let indicator_y = settings_nav_indicator_y(active_section);
    let ui_font = ui_font_px(theme);

    let mut nav_inner = view()
        .relative()
        .w_full()
        .flex()
        .flex_col()
        .gap(px(SETTINGS_NAV_GROUP_OUTER_GAP))
        .child(
            view()
                .test_id("settings-nav-sliding-ruler")
                .absolute()
                .top(px(indicator_y))
                .left(px(0.))
                .right(px(0.))
                .h(px(SETTINGS_NAV_ITEM_HEIGHT))
                .rounded(theme.r_control)
                .bg(theme.active)
                .border_1()
                .border_color(theme.line_strong)
                .pointer_events(PointerEvents::None)
                .child(
                    view()
                        .absolute()
                        .left(px(0.))
                        .top(px(7.))
                        .w(px(3.))
                        .h(px(20.))
                        .rounded(px(2.))
                        .bg(theme.brand),
                ),
        );

    for group in SettingsGroup::ALL {
        let mut group_box = view()
            .flex()
            .flex_col()
            .gap(px(SETTINGS_NAV_GROUP_INNER_GAP))
            .child(
                view()
                    .h(px(SETTINGS_NAV_GROUP_HEADER_HEIGHT))
                    .px(px(8.))
                    .flex()
                    .items_center()
                    .child(
                        text(group.label())
                            .text_size(ui_font)
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(theme.text_faint),
                    ),
            );

        for &section in group.sections() {
            let selected = section == active_section;
            let hover_bg = theme.hover;
            let press_bg = theme.press_bg();
            let cx_nav = cx.clone();
            let state_nav = Rc::clone(state);
            let count_badge = match section {
                SettingsSection::Workspaces if ws_count > 0 => Some(ws_count.to_string()),
                SettingsSection::Archived if archived_count > 0 => Some(archived_count.to_string()),
                SettingsSection::Peers if peers_count > 0 => Some(peers_count.to_string()),
                _ => None,
            };
            let show_dirty_dot = has_unsaved
                && section == active_section
                && matches!(
                    section,
                    SettingsSection::Engines | SettingsSection::Workspaces
                );

            group_box = group_box.child(with_neutral_focus(
                view()
                    .test_id(section.nav_element_id())
                    .relative()
                    .h(px(SETTINGS_NAV_ITEM_HEIGHT))
                    .px(px(10.))
                    .rounded(theme.r_control)
                    .cursor_pointer()
                    .when(!selected, |row| row.hover(move |s| s.bg(hover_bg)))
                    .active(move |s| s.bg(press_bg))
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(8.))
                    .on_press(move || {
                        *state_nav.input_composing.borrow_mut() = false;
                        if section != SettingsSection::Monitor {
                            cx_nav.store.signals.monitor_live_enabled.set(false);
                        }
                        state_nav.clear_section_ephemeral_modals(section);
                        if section == SettingsSection::Engines {
                            let prefs = cx_nav.store.preferences.get_untracked();
                            state_nav.refresh_engine_probes(&prefs);
                        } else if section == SettingsSection::Archived {
                            *state_nav.archived_loaded_for_mount.borrow_mut() = true;
                            cx_nav.dispatch(UiIntent::DispatchCore(Box::new(
                                UiCommand::ListArchivedThreads,
                            )));
                        }
                        cx_nav.dispatch(UiIntent::OpenSettings(section));
                    })
                    .child(
                        text(section_icon_glyph(section))
                            .text_size(ui_font)
                            .text_color(if selected {
                                theme.brand
                            } else {
                                theme.text_muted
                            })
                            .flex_shrink_0(),
                    )
                    .child(
                        text(section.label())
                            .flex_1()
                            .min_w(px(0.))
                            .truncate()
                            .text_size(ui_font)
                            .font_weight(if selected {
                                FontWeight::SEMIBOLD
                            } else {
                                FontWeight::MEDIUM
                            })
                            .text_color(if selected {
                                theme.text
                            } else {
                                theme.text_muted
                            }),
                    )
                    .when_some(count_badge, |row, count| {
                        row.child(
                            text(SharedString::from(count))
                                .font_family(theme.fonts.mono_stack.clone())
                                .tabular_nums()
                                .text_size(code_font_px(theme))
                                .text_color(theme.text_faint)
                                .flex_shrink_0(),
                        )
                    })
                    .when(show_dirty_dot, |row| {
                        row.child(
                            view()
                                .test_id("settings-nav-dirty-dot")
                                .size(px(7.))
                                .rounded_full()
                                .bg(theme.caution)
                                .flex_shrink_0(),
                        )
                    }),
                theme,
            ));
        }
        nav_inner = nav_inner.child(group_box);
    }

    scroll()
        .test_id("settings-nav-rail")
        .w(px(SETTINGS_NAV_WIDTH))
        .h_full()
        .flex_shrink_0()
        .bg(theme.inset)
        .border_r_1()
        .border_color(theme.line)
        .p(px(12.))
        .child(nav_inner)
        .into_element()
}

/// Routes a [`SettingsSection`] to its concrete page body (5 core pages owned by `WO-214`,
/// and `Peers` / `Usage` / `Monitor` strictly delegated to `cx.ports.settings_extra`).
pub(crate) fn render_section_body(
    cx: &FeatureCtx,
    state: &Rc<SettingsShellState>,
    theme: &NshTheme,
    section: SettingsSection,
) -> AnyElement {
    match SettingsExtraSection::from_section(section) {
        Some(extra) => cx.ports.settings_extra.render_extra_section(cx, extra),
        None => match section {
            SettingsSection::Appearance => appearance::render_page(cx, state, theme),
            SettingsSection::Engines => engines::render_page(cx, state, theme),
            SettingsSection::Background => background::render_page(cx, state, theme),
            SettingsSection::Workspaces => workspaces::render_page(cx, state, theme),
            SettingsSection::Archived => archived::render_page(cx, state, theme),
            SettingsSection::Peers | SettingsSection::Usage | SettingsSection::Monitor => {
                unreachable!("delegated to cx.ports.settings_extra")
            }
        },
    }
}

fn render_page_area(
    cx: &FeatureCtx,
    state: &Rc<SettingsShellState>,
    theme: &NshTheme,
    section: SettingsSection,
) -> AnyElement {
    let ui_font = ui_font_px(theme);
    let (has_pref_persist, pref_persist_error) = combined_preferences_persist_status();
    let feedback = state.feedback.borrow().clone();

    let header_actions = match section {
        SettingsSection::Archived => Some(archived::render_header_actions(cx, state, theme)),
        _ => None,
    };

    let header = render_page_header(theme, section, header_actions);
    let page_body = render_section_body(cx, state, theme, section);

    let state_retry = Rc::clone(state);
    let hover_bg = theme.hover;

    let content = view()
        .w_full()
        .p(px(22.))
        .flex()
        .flex_col()
        .gap(px(14.))
        .child(
            view()
                .test_id("settings-section-scope-note")
                .w_full()
                .px(px(12.))
                .py(px(8.))
                .rounded(theme.r_control)
                .bg(theme.inset)
                .border_1()
                .border_color(theme.line)
                .flex()
                .flex_row()
                .items_center()
                .justify_between()
                .gap(px(10.))
                .child(
                    text(section_scope_note(section))
                        .flex_1()
                        .min_w(px(0.))
                        .text_size(ui_font)
                        .text_color(theme.text_muted),
                )
                .when(!has_pref_persist, |row| {
                    row.child(
                        view()
                            .px(px(8.))
                            .py(px(3.))
                            .rounded(theme.r_chip)
                            .bg(theme.raised)
                            .border_1()
                            .border_color(theme.line)
                            .flex_shrink_0()
                            .child(
                                text("仅本次生效")
                                    .text_size(ui_font)
                                    .text_color(theme.text_muted),
                            ),
                    )
                }),
        )
        .when_some(pref_persist_error, |col, err| {
            let sig = theme.signal(SignalPriority::Error);
            let st_retry = Rc::clone(&state_retry);
            col.child(
                view()
                    .test_id("settings-persist-error-banner")
                    .w_full()
                    .px(px(12.))
                    .py(px(10.))
                    .rounded(theme.r_control)
                    .bg(sig.bg)
                    .border_1()
                    .border_color(sig.border)
                    .flex()
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .gap(px(10.))
                    .child(
                        text(SharedString::from(err))
                            .flex_1()
                            .min_w(px(0.))
                            .text_size(ui_font)
                            .text_color(sig.ink),
                    )
                    .child(
                        view()
                            .test_id("btn-settings-retry-persist")
                            .px(px(12.))
                            .h(px(32.))
                            .rounded(theme.r_control)
                            .bg(theme.panel)
                            .border_1()
                            .border_color(theme.line_strong)
                            .cursor_pointer()
                            .hover(move |s| s.bg(hover_bg))
                            .flex()
                            .items_center()
                            .flex_shrink_0()
                            .on_press(move || match retry_all_preferences_persistence() {
                                Ok(()) => {
                                    st_retry
                                        .show_toast(ToastTone::Success, "偏好与主题已保存到磁盘");
                                }
                                Err(e) => {
                                    st_retry.show_toast(ToastTone::Error, e);
                                }
                            })
                            .child(text("重试保存").text_size(ui_font).text_color(theme.text)),
                    ),
            )
        })
        .when_some(feedback, |col, (is_error, msg)| {
            let sig = theme.signal(if is_error {
                SignalPriority::Error
            } else {
                SignalPriority::Success
            });
            col.child(
                view()
                    .test_id("settings-feedback-banner")
                    .w_full()
                    .px(px(12.))
                    .py(px(10.))
                    .rounded(theme.r_control)
                    .bg(sig.bg)
                    .border_1()
                    .border_color(sig.border)
                    .child(
                        text(SharedString::from(msg))
                            .text_size(ui_font)
                            .text_color(sig.ink),
                    ),
            )
        })
        .child(header)
        .child(page_body);

    scroll()
        .test_id("settings-page-scroll")
        .flex_1()
        .h_full()
        .min_w(px(0.))
        .child(content)
        .into_element()
}

fn render_page_header(
    theme: &NshTheme,
    section: SettingsSection,
    actions: Option<AnyElement>,
) -> AnyElement {
    let ui_font = ui_font_px(theme);
    let heading_font = heading_font_px(theme);

    view()
        .w_full()
        .pb(px(14.))
        .border_b_1()
        .border_color(theme.line)
        .flex()
        .flex_row()
        .items_end()
        .justify_between()
        .gap(px(16.))
        .child(
            view()
                .flex_1()
                .min_w(px(0.))
                .flex()
                .flex_col()
                .gap(px(4.))
                .child(
                    text(SharedString::from(format!(
                        "设置 / {} / {}",
                        section_group(section).label(),
                        section.key()
                    )))
                    .font_family(theme.fonts.mono_stack.clone())
                    .text_size(code_font_px(theme))
                    .text_color(theme.text_faint),
                )
                .child(
                    text(section.label())
                        .text_size(heading_font)
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(theme.text),
                )
                .child(
                    text(section_subtitle(section))
                        .text_size(ui_font)
                        .text_color(theme.text_muted),
                ),
        )
        .when_some(actions, |header, act| {
            header.child(
                view()
                    .flex_shrink_0()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(8.))
                    .child(act),
            )
        })
        .into_element()
}

fn render_confirm_modal(
    cx: &FeatureCtx,
    state: &Rc<SettingsShellState>,
    theme: &NshTheme,
) -> Option<AnyElement> {
    let modal = state.confirm_modal.borrow().clone()?;
    let err_sig = theme.signal(SignalPriority::Error);
    let ui_font = ui_font_px(theme);
    let heading_font = heading_font_px(theme);
    let hover_bg = theme.hover;
    let press_bg = theme.press_bg();
    let press_danger_bg = theme.press_danger_bg();

    let (backdrop_id, dialog_id, title, body, cancel_id, cancel_label, confirm_id, confirm_label) =
        match &modal {
            SettingsConfirmModal::DeleteSlashTemplate { name } => (
                "settings-delete-template-confirm-backdrop",
                "settings-delete-template-confirm-dialog",
                format!("确认删除自定义 `/` 模板 /{name}？"),
                "将从本地配置移除该自定义模板，并立即同步主窗口的 `/` 补全列表，删除后无法撤销。"
                    .to_string(),
                "btn-cancel-delete-tpl-confirm",
                "取消",
                "btn-confirm-delete-tpl",
                "确认删除",
            ),
            SettingsConfirmModal::RemoveWorkspace { name, .. } => (
                "settings-remove-workspace-confirm-backdrop",
                "settings-remove-workspace-confirm-dialog",
                "确认移除工作区".to_string(),
                format!(
                    "确定移除工作区「{name}」吗？其内部的所有历史会话将自动移动到「未分类」，不会删除聊天记录。"
                ),
                "btn-cancel-remove-ws-confirm",
                "取消",
                "btn-confirm-remove-ws",
                "确认移除",
            ),
            SettingsConfirmModal::PurgeAllArchived { count } => (
                "settings-purge-archived-confirm-backdrop",
                "settings-purge-archived-confirm-dialog",
                "确认一键彻底删除？".to_string(),
                format!("确定彻底删除全部 {count} 条已归档会话？此操作不可恢复。"),
                "btn-cancel-purge-archived-confirm",
                "取消",
                "btn-confirm-purge-archived",
                "确认彻底删除",
            ),
            SettingsConfirmModal::DiscardUnsavedAndClose => (
                "settings-unsaved-close-confirm-backdrop",
                "settings-unsaved-close-confirm-dialog",
                "存在未保存的修改".to_string(),
                "当前设置表单还有尚未保存的改动，关闭窗口将丢弃这些修改。".to_string(),
                "btn-cancel-unsaved-close",
                "继续编辑",
                "btn-confirm-discard-close",
                "放弃修改并关闭",
            ),
        };

    let state_bg = Rc::clone(state);
    let state_cancel = Rc::clone(state);
    let state_confirm = Rc::clone(state);
    let cx_confirm = cx.clone();

    Some(
        view()
            .test_id(backdrop_id)
            .absolute()
            .top(px(0.))
            .bottom(px(0.))
            .left(px(0.))
            .right(px(0.))
            .bg(theme.scrim)
            .pointer_events(PointerEvents::Auto)
            .flex()
            .items_center()
            .justify_center()
            .p(px(24.))
            .on_press(move || {
                state_bg.set_confirm_modal(None);
            })
            .child(
                view()
                    .test_id(dialog_id)
                    .w(px(460.))
                    .max_w_full()
                    .p(px(18.))
                    .rounded(theme.r_dock)
                    .bg(theme.floating)
                    .border_1()
                    .border_color(err_sig.border)
                    .shadow(theme.sh_dock.clone())
                    .flex()
                    .flex_col()
                    .gap(px(14.))
                    .child(
                        text(SharedString::from(title))
                            .text_size(heading_font)
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(theme.text),
                    )
                    .child(
                        text(SharedString::from(body))
                            .text_size(ui_font)
                            .text_color(theme.text_muted),
                    )
                    .child(
                        view()
                            .flex()
                            .flex_row()
                            .items_center()
                            .justify_end()
                            .gap(px(10.))
                            .child(
                                view()
                                    .test_id(cancel_id)
                                    .min_w(px(MIN_DANGEROUS_HIT_SIZE))
                                    .h(px(34.))
                                    .px(px(14.))
                                    .rounded(theme.r_control)
                                    .bg(theme.panel)
                                    .border_1()
                                    .border_color(theme.line_strong)
                                    .cursor_pointer()
                                    .hover(move |s| s.bg(hover_bg))
                                    .active(move |s| s.bg(press_bg))
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .on_press(move || {
                                        state_cancel.set_confirm_modal(None);
                                    })
                                    .child(
                                        text(cancel_label)
                                            .text_size(ui_font)
                                            .text_color(theme.text),
                                    ),
                            )
                            .child(
                                view()
                                    .test_id(confirm_id)
                                    .min_w(px(MIN_DANGEROUS_HIT_SIZE))
                                    .h(px(34.))
                                    .px(px(14.))
                                    .rounded(theme.r_control)
                                    .bg(err_sig.bg)
                                    .border_1()
                                    .border_color(err_sig.border)
                                    .cursor_pointer()
                                    .hover(|s| s.opacity(0.9))
                                    .active(move |s| s.bg(press_danger_bg))
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .on_press(move || {
                                        execute_confirm_modal(
                                            &cx_confirm,
                                            &state_confirm,
                                            modal.clone(),
                                        );
                                    })
                                    .child(
                                        text(confirm_label)
                                            .text_size(ui_font)
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(err_sig.ink),
                                    ),
                            ),
                    ),
            )
            .into_element(),
    )
}

pub(crate) fn execute_confirm_modal(
    cx: &FeatureCtx,
    state: &Rc<SettingsShellState>,
    modal: SettingsConfirmModal,
) {
    state.set_confirm_modal(None);
    match modal {
        SettingsConfirmModal::DeleteSlashTemplate { name } => {
            cx.dispatch(UiIntent::DispatchCore(Box::new(
                UiCommand::DeleteSlashTemplate { name: name.clone() },
            )));
            state.drafts.borrow_mut().clear_template_form();
            state.clear_feedback();
            state.show_toast(
                ToastTone::Success,
                format!("已删除模板 /{name}，主窗 `/` 补全已同步"),
            );
        }
        SettingsConfirmModal::RemoveWorkspace { project_id, name } => {
            cx.dispatch(UiIntent::DispatchCore(Box::new(
                UiCommand::RemoveWorkspaceMigrateToUncategorized { project_id },
            )));
            state.clear_feedback();
            state.show_toast(
                ToastTone::Success,
                format!("已移除工作区「{name}」，历史会话已迁移至「未分类」"),
            );
        }
        SettingsConfirmModal::PurgeAllArchived { count } => {
            cx.dispatch(UiIntent::DispatchCore(Box::new(
                UiCommand::PurgeAllArchivedThreads,
            )));
            state.clear_feedback();
            state.show_toast(
                ToastTone::Success,
                format!("已请求彻底删除全部 {count} 条已归档会话"),
            );
        }
        SettingsConfirmModal::DiscardUnsavedAndClose => {
            let prefs = cx.store.preferences.get_untracked();
            let templates = cx.store.model.borrow().slash_templates.clone();
            state
                .drafts
                .borrow_mut()
                .revert_unsaved_edits(&prefs, &templates);
            state.dismiss_toast();
            cx.store.signals.monitor_live_enabled.set(false);
            cx.dispatch(UiIntent::CloseSettings);
        }
    }
}

fn render_settings_toast(state: &Rc<SettingsShellState>, theme: &NshTheme) -> Option<AnyElement> {
    let item = state.toast.borrow().current().cloned()?;
    let st = Rc::clone(state);
    let ui_font = ui_font_px(theme);
    let sig = theme.signal(item.tone.priority());
    let icon_color = if item.tone == ToastTone::Info {
        theme.text_muted
    } else {
        sig.ink
    };
    let border_color = if item.tone == ToastTone::Info {
        theme.line_strong
    } else {
        sig.border
    };
    let hover_bg = theme.hover;
    let press_bg = theme.press_bg();

    Some(
        view()
            .test_id("settings-toast-layer")
            .absolute()
            .top(px(0.))
            .bottom(px(0.))
            .left(px(0.))
            .right(px(0.))
            .pointer_events(PointerEvents::BoxNone)
            .child(
                view()
                    .test_id("settings-toast-host")
                    .absolute()
                    .top(px(TOAST_TOP_OFFSET_DEFAULT_PX))
                    .left(px(0.))
                    .right(px(0.))
                    .flex()
                    .justify_center()
                    .px(px(16.))
                    .child(
                        view()
                            .test_id("settings-toast-pill")
                            .max_w(px(520.))
                            .min_h(px(36.))
                            .px(px(14.))
                            .py(px(8.))
                            .rounded(theme.r_control)
                            .bg(theme.floating)
                            .border_1()
                            .border_color(border_color)
                            .shadow(theme.sh_floating.clone())
                            .cursor_pointer()
                            .hover(move |s| s.bg(hover_bg))
                            .active(move |s| s.bg(press_bg))
                            .on_press(move || {
                                st.dismiss_toast();
                            })
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap(px(8.))
                            .child(
                                text(item.tone.glyph())
                                    .text_size(ui_font)
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(icon_color)
                                    .flex_shrink_0(),
                            )
                            .child(
                                text(SharedString::from(item.message))
                                    .flex_1()
                                    .min_w(px(0.))
                                    .text_size(ui_font)
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(theme.text),
                            )
                            .child(
                                text("Esc")
                                    .text_size(ui_font)
                                    .text_color(theme.text_faint)
                                    .flex_shrink_0(),
                            ),
                    ),
            )
            .into_element(),
    )
}

// ---------------------------------------------------------------------------
// Shared Scheme A precision inspector layout primitives (all UI text >= 15px)
// ---------------------------------------------------------------------------

/// Hairline section container with section title and optional right-aligned description.
pub(crate) fn render_inspector_section(
    theme: &NshTheme,
    title: &'static str,
    description: Option<&str>,
) -> View {
    let ui_font = ui_font_px(theme);
    view().w_full().flex().flex_col().gap(px(0.)).child(
        view()
            .w_full()
            .pb(px(8.))
            .border_b_1()
            .border_color(theme.line)
            .flex()
            .flex_row()
            .items_baseline()
            .justify_between()
            .gap(px(12.))
            .child(
                text(title)
                    .text_size(ui_font)
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(theme.text)
                    .flex_shrink_0(),
            )
            .when_some(
                description.filter(|d| !d.trim().is_empty()),
                |head, desc| {
                    head.child(
                        text(SharedString::from(desc.to_owned()))
                            .flex_1()
                            .min_w(px(0.))
                            .text_size(ui_font)
                            .text_color(theme.text_faint)
                            .truncate(),
                    )
                },
            ),
    )
}

/// Swiss-grid two-column hairline form row (`268px` label column + right control column).
pub(crate) fn render_inspector_row(
    theme: &NshTheme,
    label: impl Into<SharedString>,
    description: Option<SharedString>,
    control: impl IntoElement,
    is_last: bool,
) -> View {
    let ui_font = ui_font_px(theme);
    view()
        .w_full()
        .py(px(12.))
        .when(!is_last, |row| row.border_b_1().border_color(theme.line))
        .flex()
        .flex_row()
        .items_center()
        .gap(px(20.))
        .child(
            view()
                .w(px(268.))
                .flex_shrink_0()
                .flex()
                .flex_col()
                .gap(px(3.))
                .child(
                    text(label.into())
                        .text_size(ui_font)
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(theme.text),
                )
                .when_some(description, |col, desc| {
                    col.child(text(desc).text_size(ui_font).text_color(theme.text_faint))
                }),
        )
        .child(
            view()
                .flex_1()
                .min_w(px(0.))
                .flex()
                .flex_row()
                .flex_wrap()
                .items_center()
                .gap(px(8.))
                .child(control),
        )
}

/// Recessed hairline sub-panel for grouped settings blocks and live previews.
pub(crate) fn render_hairline_panel(theme: &NshTheme) -> View {
    view()
        .w_full()
        .rounded(theme.r_control)
        .bg(theme.inset)
        .border_1()
        .border_color(theme.line)
        .p(px(14.))
        .flex()
        .flex_col()
        .gap(px(10.))
}

/// Compact segmented choice tray.
pub(crate) fn render_segmented_tray(theme: &NshTheme) -> View {
    view()
        .p(px(3.))
        .rounded(theme.r_control)
        .bg(theme.inset)
        .border_1()
        .border_color(theme.line)
        .flex()
        .flex_row()
        .flex_wrap()
        .items_center()
        .gap(px(4.))
}

/// Key-value diagnostic / status row (`mono == true` uses `code_font_px >= 13px`).
pub(crate) fn render_kv_row(
    theme: &NshTheme,
    label: impl Into<SharedString>,
    value: impl Into<SharedString>,
    mono: bool,
) -> View {
    let ui_font = ui_font_px(theme);
    let val_el = if mono {
        text(value.into())
            .font_family(theme.fonts.mono_stack.clone())
            .tabular_nums()
            .text_size(code_font_px(theme))
            .text_color(theme.text_muted)
            .truncate()
    } else {
        text(value.into())
            .text_size(ui_font)
            .text_color(theme.text_muted)
            .truncate()
    };

    view()
        .w_full()
        .py(px(8.))
        .border_b_1()
        .border_color(theme.line.opacity(0.65))
        .flex()
        .flex_row()
        .items_center()
        .justify_between()
        .gap(px(12.))
        .child(
            text(label.into())
                .text_size(ui_font)
                .text_color(theme.text_faint)
                .flex_shrink_0(),
        )
        .child(val_el)
}

/// Field label above inputs (`>= 15px`).
pub(crate) fn render_field_label(theme: &NshTheme, label: &'static str) -> Text {
    text(label)
        .text_size(ui_font_px(theme))
        .font_weight(FontWeight::MEDIUM)
        .text_color(theme.text_muted)
}

/// Selectable segmented choice pill (`>= 15px`).
pub(crate) fn render_choice_pill(
    test_id: &str,
    label: impl Into<SharedString>,
    selected: bool,
    theme: &NshTheme,
    on_press: impl Fn() + 'static,
) -> View {
    let hover_bg = theme.hover;
    let press_bg = theme.press_bg();
    let ui_font = ui_font_px(theme);
    let control_h = px(theme.space_control_h.0.max(32.0));

    view()
        .test_id(test_id)
        .h(control_h)
        .px(px(12.))
        .rounded(theme.r_chip)
        .cursor_pointer()
        .bg(if selected { theme.active } else { theme.inset })
        .border_1()
        .border_color(if selected {
            theme.line_strong
        } else {
            theme.line
        })
        .hover(move |s| s.bg(hover_bg))
        .active(move |s| s.bg(press_bg))
        .flex()
        .flex_row()
        .items_center()
        .justify_center()
        .gap(px(6.))
        .on_press(on_press)
        .when(selected, |pill| {
            pill.child(
                view()
                    .w(px(6.))
                    .h(px(6.))
                    .rounded_full()
                    .bg(theme.brand)
                    .flex_shrink_0(),
            )
        })
        .child(
            text(label.into())
                .text_size(ui_font)
                .font_weight(if selected {
                    FontWeight::SEMIBOLD
                } else {
                    FontWeight::MEDIUM
                })
                .text_color(if selected {
                    theme.text
                } else {
                    theme.text_muted
                }),
        )
}

/// Reusable single-line Settings text input with IME composition tracking (`>= 15px`).
#[allow(clippy::too_many_arguments)]
pub(crate) fn render_text_input(
    test_id: &str,
    value: String,
    placeholder: &str,
    theme: &NshTheme,
    state: &Rc<SettingsShellState>,
    has_error: bool,
    on_change: impl Fn(&str) + 'static,
    on_submit: Option<Rc<dyn Fn(&str)>>,
) -> View {
    let ui_font = ui_font_px(theme);
    let err_sig = theme.signal(SignalPriority::Error);
    let st_comp = Rc::clone(state);
    let st_blur = Rc::clone(state);
    let mut field = input()
        .test_id(test_id)
        .w_full()
        .h(px(theme.space_control_h.0.max(34.0)))
        .px(px(10.))
        .rounded(theme.r_control)
        .bg(if has_error { err_sig.bg } else { theme.panel })
        .border_1()
        .border_color(if has_error {
            err_sig.dot
        } else {
            theme.line_strong
        })
        .text_size(ui_font)
        .text_color(theme.text)
        .placeholder(placeholder.to_owned())
        .placeholder_color(theme.text_faint)
        .value(value)
        .auto_correct(false)
        .on_composition_change(move |comp: &Composition| {
            *st_comp.input_composing.borrow_mut() = comp.composing;
        })
        .on_blur(move || {
            *st_blur.input_composing.borrow_mut() = false;
        })
        .on_change(on_change);

    if let Some(submit_cb) = on_submit {
        let st_sub = Rc::clone(state);
        field = field.on_submit(move |val: &str| {
            if !*st_sub.input_composing.borrow() {
                submit_cb(val);
            }
        });
    }

    view().flex_1().min_w(px(0.)).child(field)
}
