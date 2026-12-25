//! Archived Threads Settings page (`SettingsSection::Archived`, `WO-214`).
//!
//! Provides search filtering, hierarchical lineage indentation, viewing archived sessions in the
//! main workbench window, restoring sessions (including archived descendants), and purging all
//! archived threads behind a secondary confirmation dialog.

use std::rc::Rc;

use nsh_core::prelude::*;
use workbench_core::command::UiCommand;
use workbench_core::model::ArchivedThreadRecord;
use workbench_core::theme::SignalPriority;

use crate::contracts::{FeatureCtx, UiIntent};
use crate::theme::{MIN_DANGEROUS_HIT_SIZE, NshTheme, ToastTone};

use super::shell::{render_inspector_section, render_text_input, ui_font_px};
use super::state::{SettingsConfirmModal, SettingsShellState, filter_archived_threads};

/// Right-aligned page header actions: Refresh + Purge All Archived (with secondary confirmation).
pub fn render_header_actions(
    cx: &FeatureCtx,
    state: &Rc<SettingsShellState>,
    theme: &NshTheme,
) -> AnyElement {
    let archived_count = cx.store.model.borrow().archived_threads.len();
    let has_archived = archived_count > 0;
    let ui_font = ui_font_px(theme);
    let err_sig = theme.signal(SignalPriority::Error);
    let hover_bg = theme.hover;
    let press_bg = theme.press_bg();
    let press_danger_bg = theme.press_danger_bg();

    let cx_refresh = cx.clone();
    let st_refresh = Rc::clone(state);
    let st_purge = Rc::clone(state);

    view()
        .flex()
        .flex_row()
        .items_center()
        .gap(px(8.))
        .child(
            view()
                .test_id("settings-btn-refresh-archived")
                .h(px(34.))
                .px(px(12.))
                .rounded(theme.r_control)
                .bg(theme.inset)
                .border_1()
                .border_color(theme.line_strong)
                .cursor_pointer()
                .hover(move |s| s.bg(hover_bg))
                .active(move |s| s.bg(press_bg))
                .flex()
                .items_center()
                .on_press(move || {
                    cx_refresh.dispatch(UiIntent::DispatchCore(Box::new(
                        UiCommand::ListArchivedThreads,
                    )));
                    st_refresh.show_toast(ToastTone::Info, "已刷新归档会话列表");
                })
                .child(
                    text("刷新列表")
                        .text_size(ui_font)
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(theme.text),
                ),
        )
        .child(
            view()
                .test_id("settings-btn-purge-all-archived")
                .min_w(px(MIN_DANGEROUS_HIT_SIZE))
                .h(px(34.))
                .px(px(12.))
                .rounded(theme.r_control)
                .bg(if has_archived {
                    err_sig.bg
                } else {
                    theme.inset
                })
                .border_1()
                .border_color(if has_archived {
                    err_sig.border
                } else {
                    theme.line
                })
                .when(has_archived, |btn| {
                    btn.cursor_pointer()
                        .hover(move |s| s.bg(err_sig.dot.opacity(0.22)))
                        .active(move |s| s.bg(press_danger_bg))
                        .on_press(move || {
                            st_purge.set_confirm_modal(Some(
                                SettingsConfirmModal::PurgeAllArchived {
                                    count: archived_count,
                                },
                            ));
                        })
                })
                .when(!has_archived, |btn| btn.opacity(0.5))
                .flex()
                .items_center()
                .child(
                    text("一键彻底删除")
                        .text_size(ui_font)
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(if has_archived {
                            err_sig.ink
                        } else {
                            theme.text_ghost
                        }),
                ),
        )
        .into_element()
}

pub fn render_page(
    cx: &FeatureCtx,
    state: &Rc<SettingsShellState>,
    theme: &NshTheme,
) -> AnyElement {
    let ui_font = ui_font_px(theme);
    let archived_threads = cx.store.model.borrow().archived_threads.clone();
    let query = state.drafts.borrow().archived_search_query.clone();
    let filtered = filter_archived_threads(&archived_threads, &query);

    let total = archived_threads.len();
    let root_count = archived_threads
        .iter()
        .filter(|r| r.hierarchy_depth == 0)
        .count();
    let nested_count = total.saturating_sub(root_count);

    let summary_desc = if total == 0 {
        "共 0 条 · 归档后的会话会从主侧栏隐藏但保留历史".to_string()
    } else if nested_count > 0 {
        format!("共 {total} 条（含 {root_count} 个顶层与 {nested_count} 个嵌套子会话）")
    } else {
        format!("共 {total} 条 · 可随时查看详情、恢复到主侧栏或彻底清理")
    };

    let st_search = Rc::clone(state);
    let mut section = render_inspector_section(theme, "已归档会话列表", Some(&summary_desc)).child(
        view()
            .pt(px(12.))
            .pb(px(8.))
            .flex()
            .flex_row()
            .items_center()
            .gap(px(10.))
            .child(render_text_input(
                "settings-archived-search-input",
                query.clone(),
                "搜索已归档会话标题、工作区或引擎…",
                theme,
                state,
                false,
                move |q: &str| {
                    st_search.drafts.borrow_mut().archived_search_query = q.to_owned();
                    st_search.bump();
                },
                None,
            )),
    );

    if archived_threads.is_empty() {
        section = section.child(
            view()
                .py(px(22.))
                .flex()
                .flex_col()
                .gap(px(8.))
                .child(
                    text("暂无已归档会话")
                        .text_size(ui_font)
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(theme.text_muted),
                )
                .child(
                    text("在主窗口左侧会话列表右键点击任意本地会话并选择「归档…」后，该会话及其嵌套子会话将汇总于此。")
                        .text_size(ui_font)
                        .text_color(theme.text_faint),
                ),
        );
    } else if filtered.is_empty() {
        section = section.child(
            view().py(px(20.)).child(
                text(SharedString::from(format!(
                    "未找到包含「{}」的已归档会话",
                    query.trim()
                )))
                .text_size(ui_font)
                .text_color(theme.text_faint),
            ),
        );
    } else {
        let len = filtered.len();
        for (idx, rec) in filtered.iter().enumerate() {
            section = section.child(render_archived_row(
                cx,
                state,
                theme,
                idx,
                rec,
                idx + 1 == len,
            ));
        }
    }

    view()
        .test_id("settings-page-archived")
        .w_full()
        .flex()
        .flex_col()
        .gap(px(16.))
        .child(section)
        .into_element()
}

fn render_archived_row(
    cx: &FeatureCtx,
    state: &Rc<SettingsShellState>,
    theme: &NshTheme,
    idx: usize,
    rec: &ArchivedThreadRecord,
    is_last: bool,
) -> View {
    let ui_font = ui_font_px(theme);
    let hover_bg = theme.hover;
    let press_bg = theme.press_bg();
    let press_ink_bg = theme.press_ink_bg();

    let indent_px = (rec.hierarchy_depth.min(4) as f32) * 18.0;
    let tid_view = rec.thread.id.clone();
    let tid_restore = rec.thread.id.clone();
    let title_restore = rec.thread.title.clone();
    let desc_count = rec.archived_descendant_count;
    let include_descendants = desc_count > 0;
    let restore_label = if desc_count > 0 {
        format!("恢复（含 {desc_count} 子会话）")
    } else {
        "取消归档".to_string()
    };

    let cx_view = cx.clone();
    let st_view = Rc::clone(state);
    let cx_restore = cx.clone();
    let st_restore = Rc::clone(state);

    view()
        .test_id(&format!("settings-archived-row-{idx}"))
        .w_full()
        .pl(px(indent_px))
        .py(px(12.))
        .when(!is_last, |row| row.border_b_1().border_color(theme.line))
        .flex()
        .flex_row()
        .items_center()
        .justify_between()
        .gap(px(12.))
        .child(
            view()
                .flex_1()
                .min_w(px(0.))
                .flex()
                .flex_col()
                .gap(px(6.))
                .child(
                    view()
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(6.))
                        .min_w(px(0.))
                        .when(rec.hierarchy_depth > 0, |row| {
                            row.child(
                                text("↳")
                                    .font_family(theme.fonts.mono_stack.clone())
                                    .text_size(ui_font)
                                    .text_color(theme.text_faint)
                                    .flex_shrink_0(),
                            )
                        })
                        .child(
                            text(SharedString::from(rec.thread.title.clone()))
                                .flex_1()
                                .min_w(px(0.))
                                .text_size(ui_font)
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(theme.text)
                                .truncate(),
                        ),
                )
                .child(
                    view()
                        .flex()
                        .flex_row()
                        .flex_wrap()
                        .items_center()
                        .gap(px(6.))
                        .child(meta_chip(theme, rec.thread.harness.label(), true))
                        .child(meta_chip(theme, rec.workspace_name.clone(), false))
                        .child(meta_chip(
                            theme,
                            format!("归档于 {}", rec.archived_label),
                            false,
                        ))
                        .when(rec.archived_descendant_count > 0, |row| {
                            row.child(meta_chip(
                                theme,
                                format!("含 {} 个子会话", rec.archived_descendant_count),
                                false,
                            ))
                        })
                        .when_some(
                            rec.parent_title.as_deref().filter(|s| !s.trim().is_empty()),
                            |row, parent_title| {
                                row.child(meta_chip(theme, format!("上级：{parent_title}"), false))
                            },
                        ),
                ),
        )
        .child(
            view()
                .flex()
                .flex_row()
                .items_center()
                .gap(px(8.))
                .flex_shrink_0()
                .child(
                    view()
                        .test_id(&format!("settings-archived-view-{idx}"))
                        .h(px(34.))
                        .px(px(12.))
                        .rounded(theme.r_control)
                        .bg(theme.inset)
                        .border_1()
                        .border_color(theme.line_strong)
                        .cursor_pointer()
                        .hover(move |s| s.bg(hover_bg))
                        .active(move |s| s.bg(press_bg))
                        .flex()
                        .items_center()
                        .on_press(move || {
                            cx_view.dispatch(UiIntent::SelectThread {
                                host_id: None,
                                shared_workspace_id: None,
                                thread_id: tid_view.clone(),
                                target_seq: None,
                            });
                            st_view.show_toast(ToastTone::Info, "已在主窗口打开该归档会话");
                        })
                        .child(
                            text("查看")
                                .text_size(ui_font)
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(theme.text),
                        ),
                )
                .child(
                    view()
                        .test_id(&format!("settings-archived-restore-{idx}"))
                        .h(px(34.))
                        .px(px(12.))
                        .rounded(theme.r_control)
                        .bg(theme.ink)
                        .cursor_pointer()
                        .hover(|s| s.opacity(0.9))
                        .active(move |s| s.bg(press_ink_bg))
                        .flex()
                        .items_center()
                        .on_press(move || {
                            restore_archived_thread(
                                &cx_restore,
                                &st_restore,
                                tid_restore.clone(),
                                title_restore.clone(),
                                include_descendants,
                                desc_count,
                            );
                        })
                        .child(
                            text(SharedString::from(restore_label))
                                .text_size(ui_font)
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(theme.ink_fg),
                        ),
                ),
        )
}

pub(crate) fn restore_archived_thread(
    cx: &FeatureCtx,
    state: &Rc<SettingsShellState>,
    thread_id: String,
    title: String,
    include_descendants: bool,
    descendant_count: usize,
) {
    cx.dispatch(UiIntent::DispatchCore(Box::new(
        UiCommand::UnarchiveThread {
            thread_id,
            include_descendants,
        },
    )));
    let msg = if include_descendants && descendant_count > 0 {
        format!("已恢复「{title}」（含 {descendant_count} 个子会话）到主列表")
    } else {
        format!("已恢复「{title}」到主列表")
    };
    state.show_toast(ToastTone::Success, msg);
}

fn meta_chip(theme: &NshTheme, label: impl Into<SharedString>, emphasized: bool) -> View {
    view()
        .px(px(8.))
        .py(px(2.))
        .rounded(theme.r_chip)
        .bg(if emphasized { theme.panel } else { theme.inset })
        .border_1()
        .border_color(if emphasized {
            theme.line_strong
        } else {
            theme.line
        })
        .flex()
        .items_center()
        .child(
            text(label.into())
                .text_size(ui_font_px(theme))
                .font_weight(if emphasized {
                    FontWeight::MEDIUM
                } else {
                    FontWeight::NORMAL
                })
                .text_color(if emphasized {
                    theme.text
                } else {
                    theme.text_muted
                }),
        )
}
