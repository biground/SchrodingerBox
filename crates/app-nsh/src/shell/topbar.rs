//! Optical 44 DIP topbar with native window controls (46 DIP), progressive header budget,
//! update availability pill, pipeline badge, memory summary, OS launchers, `Ctrl+K`, and Settings
//! (`WO-200 §6.4`, `F7`: zero `< 15px` font sizes, real window active/maximized state, readable
//! session tab titles with stable ID keys).

use nsh_core::prelude::*;
use workbench_core::layout::WindowChromeMode;

use crate::config::shortcut_label;
use crate::contracts::{FeatureCtx, ReviewSubTab, RightPanelRoute, UiIntent};
use crate::store::{UiStore, select_topbar_summary};
use crate::theme::{NshTheme, SessionNavMode, with_neutral_focus};
use crate::window::{SettingsSection, TOPBAR_HEIGHT, drag_spacer, render_window_controls};

use super::layout::compute_header_plan;

/// Formats the optional topbar update pill label (`A/settings/updater.rs:195`).
pub fn format_update_pill_label(tag_name: Option<&str>) -> Option<String> {
    let tag = tag_name?.trim();
    if tag.is_empty() {
        return None;
    }
    Some(format!("更新 v{}", tag.trim_start_matches('v')))
}

/// Resolves a human-readable title for a stable session `tab_key` (`local:<id>` /
/// `remote:<host>:<id>`), preserving the original `tab_key` as the immutable identity key.
pub fn resolve_session_tab_title(store: &UiStore, tab_key: &str) -> String {
    let model = store.model.borrow();
    if let Some(local_id) = tab_key.strip_prefix("local:") {
        if let Some(t) = model.threads.iter().find(|t| t.id == local_id).or_else(|| {
            model
                .viewing_archived_thread
                .as_ref()
                .filter(|t| t.id == local_id)
        }) {
            let trimmed = t.title.trim();
            if !trimmed.is_empty() {
                return trimmed.to_owned();
            }
        }
        return format!("会话 {}", short_tab_fallback(local_id));
    }
    if let Some(rest) = tab_key.strip_prefix("remote:")
        && let Some((host_id, thread_id)) = rest.split_once(':')
    {
        if let Some(active) = model.active_remote_thread.as_ref()
            && active.host_id == host_id
            && active.summary.thread_id == thread_id
        {
            let trimmed = active.summary.title.trim();
            if !trimmed.is_empty() {
                return trimmed.to_owned();
            }
        }
        if let Some(host_state) = model.remote_host_states.get(host_id)
            && let Some(summary) = host_state.threads.iter().find(|t| t.thread_id == thread_id)
        {
            let trimmed = summary.title.trim();
            if !trimmed.is_empty() {
                return trimmed.to_owned();
            }
        }
        return format!("远端 {}", short_tab_fallback(thread_id));
    }
    if tab_key == super::session_tabs::DRAFT_TAB_KEY {
        return "新会话".to_owned();
    }
    tab_key.to_owned()
}

fn short_tab_fallback(id: &str) -> &str {
    if id.len() <= 8 {
        id
    } else {
        id.get(..8).unwrap_or(id)
    }
}

/// Renders the 44 DIP optical topbar bar (plus optional 37 DIP session tab strip in `Tabs` mode).
pub fn render_topbar(cx: FeatureCtx, theme: &NshTheme, vw: f32) -> AnyElement {
    let summary = select_topbar_summary(&cx.store);
    let prefs = cx.store.preferences.get();
    let chrome = cx.store.chrome_mode;
    let plan = compute_header_plan(
        vw,
        chrome,
        summary.pending_interactions,
        summary.changes_count,
        prefs.session_nav_mode == SessionNavMode::Tabs,
    );
    let pipeline = cx.store.signals.pipeline_label.get();
    let memory_label = cx.store.signals.memory_summary_label.get();
    let update_pill = cx.store.signals.update_pill_label.get();
    let window_active = cx.store.signals.workbench_window_active.get();
    let window_maximized = cx.store.signals.workbench_window_maximized.get();

    let cx_sidebar = cx.clone();
    let cx_folder = cx.clone();
    let cx_term = cx.clone();
    let cx_palette = cx.clone();
    let cx_review = cx.clone();
    let cx_settings = cx.clone();
    let cx_update = cx.clone();

    let hover_bg = theme.hover;
    let r_control = theme.r_control;
    let r_chip = theme.r_chip;
    let text_color = theme.text;
    let muted = theme.text_muted;
    let faint = theme.text_faint;
    let line = theme.line;
    let accent_soft = theme.accent_soft;
    let accent_ink = theme.accent_ink;
    let brand = theme.brand;
    let ui_font = px(theme.typo.ui_sm_size.max(15.));

    let show_pending = summary.pending_interactions > 0 || !plan.hide_zero_signals;
    let show_changes = !plan.collapse_non_pending_signals
        && (summary.changes_count > 0 || !plan.hide_zero_signals);
    // Keep at least a compact right-panel trigger reachable even on narrow 640-759 DIP viewports (`F7`).
    let show_right_trigger = show_pending || show_changes || vw < 760.0;
    let show_title = prefs.session_nav_mode != SessionNavMode::Tabs;

    let top_row = view()
        .test_id("shell-topbar")
        .w_full()
        .h(px(TOPBAR_HEIGHT))
        .flex_shrink_0()
        .bg(theme.backdrop_tints.titlebar)
        .border_b_1()
        .border_color(line)
        .flex()
        .flex_row()
        .items_center()
        .pl(px(10.))
        .pr(if chrome == WindowChromeMode::Custom {
            px(0.)
        } else {
            px(10.)
        })
        .gap(px(6.))
        // Sidebar toggle button (reachable across all widths including narrow < 760 DIP)
        .child(with_neutral_focus(
            view()
                .test_id("topbar-sidebar-toggle")
                .w(px(28.))
                .h(px(28.))
                .rounded(r_control)
                .flex()
                .items_center()
                .justify_center()
                .cursor_pointer()
                .hover(move |s| s.bg(hover_bg))
                .on_press(move || cx_sidebar.dispatch(UiIntent::ToggleSidebar))
                .child(text("☰").text_size(ui_font).text_color(muted)),
            theme,
        ))
        // Workspace pill + quick OS folder/terminal launchers
        .when(plan.show_workspace_label, |row| {
            row.child(
                view()
                    .test_id("topbar-workspace-chip")
                    .h(px(28.))
                    .px(px(8.))
                    .rounded(r_control)
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(6.))
                    .cursor_pointer()
                    .hover(move |s| s.bg(hover_bg))
                    .on_press(move || {
                        cx_folder.dispatch(UiIntent::OpenWorkspaceInOs {
                            open_terminal: false,
                        })
                    })
                    .child(
                        text(SharedString::from(summary.workspace_name.clone()))
                            .text_size(ui_font)
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(text_color),
                    ),
            )
            .child(
                view()
                    .test_id("topbar-open-terminal")
                    .h(px(28.))
                    .px(px(6.))
                    .rounded(r_chip)
                    .flex()
                    .items_center()
                    .cursor_pointer()
                    .hover(move |s| s.bg(hover_bg))
                    .on_press(move || {
                        cx_term.dispatch(UiIntent::OpenWorkspaceInOs {
                            open_terminal: true,
                        })
                    })
                    .child(text(">_").text_size(ui_font).text_color(muted)),
            )
        })
        // Session title (hidden in Tabs mode per WO-026)
        .when(show_title, |row| {
            let title = summary
                .thread_title
                .clone()
                .unwrap_or_else(|| "新会话".to_owned());
            row.child(
                text(SharedString::from(title))
                    .text_size(ui_font)
                    .text_color(muted),
            )
        })
        // Native drag spacer for custom chrome
        .child(drag_spacer(chrome))
        // Diagnostic pipeline micro-badge (compliant >= 15px UI font size, `F7`)
        .when(!plan.compact, |row| {
            row.child(
                view()
                    .test_id("topbar-pipeline-badge")
                    .h(px(26.))
                    .px(px(8.))
                    .rounded(r_chip)
                    .border_1()
                    .border_color(line)
                    .flex()
                    .items_center()
                    .child(text(pipeline).text_size(ui_font).text_color(faint)),
            )
        })
        // Optional update availability pill (`A/layout/view.rs:2195`)
        .when_some(update_pill, |row, label| {
            row.child(
                view()
                    .test_id("topbar-update-pill")
                    .h(px(28.))
                    .max_w(px(168.))
                    .px(px(8.))
                    .rounded(r_chip)
                    .bg(accent_soft)
                    .border_1()
                    .border_color(brand.opacity(0.35))
                    .flex()
                    .items_center()
                    .cursor_pointer()
                    .hover(move |s| s.bg(hover_bg))
                    .on_press(move || {
                        cx_update.dispatch(UiIntent::OpenSettings(SettingsSection::Appearance))
                    })
                    .child(
                        text(SharedString::from(label))
                            .text_size(ui_font)
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(accent_ink),
                    ),
            )
        })
        // Memory summary badge (visible-gated 5s telemetry)
        .when(plan.show_memory, |row| {
            row.when_some(memory_label, |r, mem| {
                r.child(
                    view()
                        .test_id("topbar-memory-pill")
                        .h(px(26.))
                        .px(px(8.))
                        .rounded(r_chip)
                        .border_1()
                        .border_color(line)
                        .flex()
                        .items_center()
                        .child(
                            text(SharedString::from(mem))
                                .text_size(ui_font)
                                .text_color(muted),
                        ),
                )
            })
        })
        // Review / Right-panel drawer trigger
        .when(show_right_trigger, |row| {
            let label = if plan.compact
                && summary.pending_interactions == 0
                && summary.changes_count == 0
            {
                "面板".to_owned()
            } else {
                format!(
                    "审阅 {}/{}",
                    summary.pending_interactions, summary.changes_count
                )
            };
            row.child(
                view()
                    .test_id("topbar-review-signal")
                    .h(px(28.))
                    .px(px(8.))
                    .rounded(r_control)
                    .border_1()
                    .border_color(line)
                    .flex()
                    .items_center()
                    .cursor_pointer()
                    .hover(move |s| s.bg(hover_bg))
                    .on_press(move || {
                        cx_review.dispatch(UiIntent::OpenRightRoute(RightPanelRoute::Review(
                            ReviewSubTab::Pending,
                        )))
                    })
                    .child(
                        text(SharedString::from(label))
                            .text_size(ui_font)
                            .text_color(muted),
                    ),
            )
        })
        // Ctrl+K Command Palette trigger
        .child(with_neutral_focus(
            view()
                .test_id("topbar-palette-btn")
                .h(px(28.))
                .px(px(8.))
                .rounded(r_control)
                .border_1()
                .border_color(line)
                .flex()
                .items_center()
                .cursor_pointer()
                .hover(move |s| s.bg(hover_bg))
                .on_press(move || {
                    cx_palette.dispatch(UiIntent::OpenPalette {
                        initial_query: None,
                    })
                })
                .child(
                    text(SharedString::from(if plan.show_search_label {
                        format!("搜索与命令 ({})", shortcut_label("Ctrl+K"))
                    } else {
                        shortcut_label("Ctrl+K")
                    }))
                    .text_size(ui_font)
                    .text_color(muted),
                ),
            theme,
        ))
        // Settings window button
        .child(with_neutral_focus(
            view()
                .test_id("topbar-settings-btn")
                .h(px(28.))
                .px(px(8.))
                .rounded(r_control)
                .flex()
                .items_center()
                .cursor_pointer()
                .hover(move |s| s.bg(hover_bg))
                .on_press(move || {
                    cx_settings.dispatch(UiIntent::OpenSettings(SettingsSection::Appearance))
                })
                .child(text("设置").text_size(ui_font).text_color(muted)),
            theme,
        ))
        // Native-hit-tested window controls reflecting real window active & maximized state
        .when(chrome == WindowChromeMode::Custom, |row| {
            row.child(render_window_controls(
                theme,
                true,
                window_active,
                window_maximized,
            ))
        });

    if prefs.session_nav_mode != SessionNavMode::Tabs {
        return top_row.into_element();
    }

    let tabs_strip = render_session_tabs_strip(cx, theme);
    view()
        .w_full()
        .flex()
        .flex_col()
        .flex_shrink_0()
        .child(top_row)
        .child(tabs_strip)
        .into_element()
}

fn render_session_tabs_strip(cx: FeatureCtx, theme: &NshTheme) -> AnyElement {
    let _ = cx.store.signals.session_tabs_rev.get();
    let (tabs, active) = {
        let state = cx.store.session_tabs.borrow();
        (state.tabs.clone(), state.active_tab.clone())
    };
    let line = theme.line;
    let panel = theme.inset;
    let active_bg = theme.panel;
    let text_color = theme.text;
    let muted = theme.text_muted;
    let r_control = theme.r_control;
    let ui_font = px(theme.typo.ui_sm_size.max(15.));

    let mut strip = view()
        .test_id("shell-session-tabs-strip")
        .w_full()
        .h(px(super::session_tabs::TAB_STRIP_HEIGHT))
        .px(px(8.))
        .bg(panel)
        .border_b_1()
        .border_color(line)
        .flex()
        .flex_row()
        .items_center()
        .gap(px(4.));

    for key in tabs {
        let is_active = active.as_deref() == Some(key.as_str());
        let display_title = resolve_session_tab_title(&cx.store, &key);
        let cx_sw = cx.clone();
        let cx_cl = cx.clone();
        let key_sw = key.clone();
        let key_cl = key;
        strip = strip.child(
            view()
                .h(px(28.))
                .px(px(10.))
                .rounded(r_control)
                .bg(if is_active {
                    active_bg
                } else {
                    Hsla::transparent_black()
                })
                .border_1()
                .border_color(if is_active {
                    line
                } else {
                    Hsla::transparent_black()
                })
                .flex()
                .flex_row()
                .items_center()
                .gap(px(6.))
                .cursor_pointer()
                .on_press(move || {
                    cx_sw.dispatch(UiIntent::SwitchSessionTab {
                        tab_key: key_sw.clone(),
                    })
                })
                .child(
                    text(SharedString::from(display_title))
                        .text_size(ui_font)
                        .text_color(if is_active { text_color } else { muted }),
                )
                .child(
                    view()
                        .px(px(4.))
                        .cursor_pointer()
                        .on_press(move || {
                            cx_cl.dispatch(UiIntent::CloseSessionTab {
                                tab_key: key_cl.clone(),
                            })
                        })
                        .child(text("×").text_size(ui_font).text_color(muted)),
                ),
        );
    }

    strip.into_element()
}
