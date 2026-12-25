//! `会话 -> 后台` sub-tab: Agy detached background tasks, running subagents, and live running
//! tool calls with direct jump-to-tool-card actions (`WO-211`).

use nsh_core::prelude::*;

use crate::contracts::{FeatureCtx, UiIntent};
use crate::theme::{current_theme, with_neutral_focus};

use super::session_context::build_session_context;

/// Renders the `会话 -> 后台` sub-tab body.
pub fn render_background_subtab(cx: FeatureCtx) -> AnyElement {
    let theme = current_theme();
    let ui_font = px(theme.typo.ui_sm_size.max(15.));
    let hover_bg = theme.hover;

    let ctx_snap = {
        let model = cx.store.model.borrow();
        build_session_context(&model)
    };

    let mut body = scroll()
        .test_id("workspace-background-scroll")
        .flex_1()
        .min_h(px(0.))
        .w_full()
        .p(px(12.))
        .flex()
        .flex_col()
        .gap(px(10.));

    let has_agy_bg = ctx_snap.agy_background.as_ref().is_some_and(|bg| {
        !bg.tasks.is_empty() || !bg.subagents.is_empty() || !bg.summary.trim().is_empty()
    });

    if !has_agy_bg && ctx_snap.running_tools.is_empty() {
        return body
            .child(
                view()
                    .test_id("workspace-background-empty")
                    .w_full()
                    .py(px(24.))
                    .px(px(12.))
                    .rounded(theme.r_shell)
                    .bg(theme.inset)
                    .border_1()
                    .border_color(theme.line)
                    .child(
                        text("当前会话暂无后台任务或运行中子代理")
                            .text_size(ui_font)
                            .text_color(theme.text_muted),
                    ),
            )
            .into_element();
    }

    if let Some(bg) = ctx_snap.agy_background {
        if !bg.summary.trim().is_empty() {
            body = body.child(
                view()
                    .test_id("workspace-background-summary")
                    .w_full()
                    .px(px(10.))
                    .py(px(8.))
                    .rounded(theme.r_control)
                    .bg(theme.inset)
                    .border_1()
                    .border_color(theme.line)
                    .child(
                        text(SharedString::from(format!(
                            "{} · {}",
                            bg.summary, bg.native_status
                        )))
                        .text_size(ui_font)
                        .text_color(theme.text)
                        .whitespace_normal(),
                    ),
            );
        }

        for (ix, task) in bg.tasks.into_iter().enumerate() {
            let tool_id = task.tool_item_id.clone();
            let can_jump = !tool_id.trim().is_empty();
            let cx_jump = cx.clone();
            let tid_opt = ctx_snap.session_id.clone();

            body = body.child(
                view()
                    .test_id(&format!("workspace-bg-task-{ix}"))
                    .w_full()
                    .p(px(12.))
                    .rounded(theme.r_shell)
                    .bg(theme.raised)
                    .border_1()
                    .border_color(theme.line)
                    .flex()
                    .flex_col()
                    .gap(px(6.))
                    .child(
                        view()
                            .w_full()
                            .flex()
                            .flex_row()
                            .items_center()
                            .justify_between()
                            .gap(px(8.))
                            .child(
                                text(SharedString::from(task.tool_name))
                                    .text_size(ui_font)
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(theme.text),
                            )
                            .child(
                                text(SharedString::from(task.status))
                                    .text_size(ui_font)
                                    .text_color(theme.text_muted),
                            ),
                    )
                    .child(
                        text(SharedString::from(task.summary))
                            .text_size(ui_font)
                            .text_color(theme.text_muted)
                            .whitespace_normal(),
                    )
                    .when(can_jump, |card| {
                        card.child(with_neutral_focus(
                            view()
                                .test_id(&format!("btn-bg-task-jump-{ix}"))
                                .px(px(10.))
                                .py(px(5.))
                                .rounded(theme.r_control)
                                .bg(theme.inset)
                                .border_1()
                                .border_color(theme.line)
                                .cursor_pointer()
                                .hover(move |s| s.bg(hover_bg))
                                .on_press(move || {
                                    cx_jump.dispatch(UiIntent::Custom {
                                        domain: "transcript",
                                        action: "jump_tool_item".to_owned(),
                                        payload: Some(format!(
                                            "{}|{}",
                                            tid_opt.as_deref().unwrap_or(""),
                                            tool_id
                                        )),
                                    });
                                })
                                .child(
                                    text("定位原工具卡")
                                        .text_size(ui_font)
                                        .text_color(theme.text),
                                ),
                            &theme,
                        ))
                    }),
            );
        }

        for (ix, sub) in bg.subagents.into_iter().enumerate() {
            let tool_id = sub.tool_item_id.clone();
            let can_jump = !tool_id.trim().is_empty();
            let role_label = sub.role.unwrap_or_else(|| "子代理".to_owned());
            let cx_jump = cx.clone();
            let tid_opt = ctx_snap.session_id.clone();

            body = body.child(
                view()
                    .test_id(&format!("workspace-bg-subagent-{ix}"))
                    .w_full()
                    .p(px(12.))
                    .rounded(theme.r_shell)
                    .bg(theme.raised)
                    .border_1()
                    .border_color(theme.line)
                    .flex()
                    .flex_col()
                    .gap(px(6.))
                    .child(
                        view()
                            .w_full()
                            .flex()
                            .flex_row()
                            .items_center()
                            .justify_between()
                            .gap(px(8.))
                            .child(
                                text(SharedString::from(role_label))
                                    .text_size(ui_font)
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(theme.text),
                            )
                            .child(
                                text(SharedString::from(sub.status))
                                    .text_size(ui_font)
                                    .text_color(theme.text_muted),
                            ),
                    )
                    .child(
                        text(SharedString::from(sub.description))
                            .text_size(ui_font)
                            .text_color(theme.text_muted)
                            .whitespace_normal(),
                    )
                    .when(can_jump, |card| {
                        card.child(with_neutral_focus(
                            view()
                                .test_id(&format!("btn-bg-sub-jump-{ix}"))
                                .px(px(10.))
                                .py(px(5.))
                                .rounded(theme.r_control)
                                .bg(theme.inset)
                                .border_1()
                                .border_color(theme.line)
                                .cursor_pointer()
                                .hover(move |s| s.bg(hover_bg))
                                .on_press(move || {
                                    cx_jump.dispatch(UiIntent::Custom {
                                        domain: "transcript",
                                        action: "jump_tool_item".to_owned(),
                                        payload: Some(format!(
                                            "{}|{}",
                                            tid_opt.as_deref().unwrap_or(""),
                                            tool_id
                                        )),
                                    });
                                })
                                .child(
                                    text("定位原工具卡")
                                        .text_size(ui_font)
                                        .text_color(theme.text),
                                ),
                            &theme,
                        ))
                    }),
            );
        }
    }

    for (ix, tool) in ctx_snap.running_tools.into_iter().enumerate() {
        let tool_id = tool.tool_item_id.clone();
        let cx_jump = cx.clone();
        let tid_opt = ctx_snap.session_id.clone();

        body = body.child(
            view()
                .test_id(&format!("workspace-running-tool-{ix}"))
                .w_full()
                .p(px(12.))
                .rounded(theme.r_shell)
                .bg(theme.raised)
                .border_1()
                .border_color(theme.line)
                .flex()
                .flex_col()
                .gap(px(6.))
                .child(
                    view()
                        .w_full()
                        .flex()
                        .flex_row()
                        .items_center()
                        .justify_between()
                        .child(
                            text(SharedString::from(tool.tool_name))
                                .text_size(ui_font)
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(theme.text),
                        )
                        .child(
                            text("运行中")
                                .text_size(ui_font)
                                .text_color(theme.signal_running_ink),
                        ),
                )
                .child(
                    text(SharedString::from(tool.summary))
                        .text_size(ui_font)
                        .text_color(theme.text_muted)
                        .whitespace_normal(),
                )
                .child(with_neutral_focus(
                    view()
                        .test_id(&format!("btn-run-tool-jump-{ix}"))
                        .px(px(10.))
                        .py(px(5.))
                        .rounded(theme.r_control)
                        .bg(theme.inset)
                        .border_1()
                        .border_color(theme.line)
                        .cursor_pointer()
                        .hover(move |s| s.bg(hover_bg))
                        .on_press(move || {
                            cx_jump.dispatch(UiIntent::Custom {
                                domain: "transcript",
                                action: "jump_tool_item".to_owned(),
                                payload: Some(format!(
                                    "{}|{}",
                                    tid_opt.as_deref().unwrap_or(""),
                                    tool_id
                                )),
                            });
                        })
                        .child(
                            text("定位原工具卡")
                                .text_size(ui_font)
                                .text_color(theme.text),
                        ),
                    &theme,
                )),
        );
    }

    body.into_element()
}
