//! Execution plan card (`AgyPlanSnapshot`, `V3-12` / `WO-050`) shared across `207` transcript
//! flow and `208` composer plan shelf.
//!
//! Displays structured plan steps, completed/in-progress/pending/skipped/failed segmented progress
//! bar, single-line focus summary, and expandable detailed checklist (`>= 15px` typography floor).

use std::rc::Rc;

use nsh_core::prelude::*;
use workbench_core::model::{AgyPlanSnapshot, AgyPlanStepStatus, sanitize_single_line_summary};

use crate::theme::{NshTheme, with_neutral_focus};

use super::{CardIcon, card_ui_font_px, render_card_svg};

/// Precomputed summary & progress metrics for an [`AgyPlanSnapshot`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlanProgressSummary {
    pub completed: usize,
    pub in_progress: usize,
    pub pending: usize,
    pub skipped: usize,
    pub failed: usize,
    pub total: usize,
    pub all_done: bool,
    pub summary_text: String,
    pub counter_label: String,
}

/// Computes structured progress counts and single-line focus summary for `plan`.
pub fn summarize_plan_snapshot(plan: &AgyPlanSnapshot) -> PlanProgressSummary {
    let mut completed = 0usize;
    let mut in_progress = 0usize;
    let mut pending = 0usize;
    let mut skipped = 0usize;
    let mut failed = 0usize;
    for entry in &plan.entries {
        match entry.status {
            AgyPlanStepStatus::Completed => completed += 1,
            AgyPlanStepStatus::InProgress => in_progress += 1,
            AgyPlanStepStatus::Pending => pending += 1,
            AgyPlanStepStatus::Skipped => skipped += 1,
            AgyPlanStepStatus::Failed => failed += 1,
        }
    }
    let total = plan.total_count();
    let all_done = total > 0 && completed == total;
    let summary_text = if let Some(focus) = plan.focus_entry() {
        let single_line = sanitize_single_line_summary(&focus.content);
        match focus.status {
            AgyPlanStepStatus::InProgress => format!("进行中：{single_line}"),
            _ => format!("待完成：{single_line}"),
        }
    } else if all_done {
        "全部完成".to_string()
    } else {
        plan.header_summary()
    };

    PlanProgressSummary {
        completed,
        in_progress,
        pending,
        skipped,
        failed,
        total,
        all_done,
        summary_text,
        counter_label: format!("{completed}/{total}"),
    }
}

/// Computes up to 10 segmented progress bar colors matching GPUI v7.2 `composer-plan-shelf`.
pub fn plan_progress_segment_colors(theme: &NshTheme, plan: &AgyPlanSnapshot) -> Vec<Hsla> {
    let total = plan.total_count();
    if total == 0 {
        return Vec::new();
    }
    let completed = plan.completed_count();
    if plan.entries.len() <= 10 {
        plan.entries
            .iter()
            .map(|entry| match entry.status {
                AgyPlanStepStatus::Completed => theme.signal_success,
                AgyPlanStepStatus::InProgress => theme.signal_running,
                AgyPlanStepStatus::Failed => theme.signal_error,
                AgyPlanStepStatus::Pending | AgyPlanStepStatus::Skipped => theme.line_strong,
            })
            .collect()
    } else {
        (0..8)
            .map(|i| {
                if completed * 8 >= (i + 1) * total {
                    theme.signal_success
                } else {
                    theme.line_strong
                }
            })
            .collect()
    }
}

/// Renders the collapsible execution plan card (`执行计划 n/m` + segmented progress bar +
/// expandable checklist), consistent with both `207` transcript flow and `208` composer dock.
pub fn render_execution_plan_card(
    theme: &NshTheme,
    plan_key: &str,
    plan: &AgyPlanSnapshot,
    expanded: bool,
    show_segments: bool,
    on_toggle_expand: Option<Rc<dyn Fn()>>,
) -> AnyElement {
    let summary = summarize_plan_snapshot(plan);
    let ui_px = card_ui_font_px(theme);
    let ui_lh = theme.typo.ui_line_height.max(ui_px + 5.0);
    let mono = theme.fonts.mono_stack.clone();
    let hover_bg = theme.hover;
    let active_bg = theme.active;

    let segment_colors = if show_segments {
        plan_progress_segment_colors(theme, plan)
    } else {
        Vec::new()
    };

    let header_base = view()
        .test_id(&format!("plan-card-toggle-{plan_key}"))
        .w_full()
        .min_h(px(38.))
        .px(px(12.))
        .py(px(6.))
        .flex()
        .flex_row()
        .items_center()
        .gap(px(8.))
        .child(render_card_svg(
            CardIcon::SquareCheck,
            15.0,
            if summary.all_done {
                theme.good_ink
            } else {
                theme.text_muted
            },
        ))
        .child(
            text("执行计划")
                .text_size(px(ui_px))
                .line_height(px(ui_lh))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(theme.text)
                .flex_shrink_0(),
        )
        .child(
            text(SharedString::from(summary.counter_label.clone()))
                .font_family(mono)
                .text_size(px(ui_px))
                .line_height(px(ui_lh))
                .font_weight(FontWeight::MEDIUM)
                .text_color(if summary.failed > 0 {
                    theme.signal_error_ink
                } else {
                    theme.good_ink
                })
                .flex_shrink_0(),
        )
        .when(!segment_colors.is_empty(), |row| {
            row.child(
                view()
                    .w(px(68.))
                    .flex_shrink_0()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(3.))
                    .children(
                        segment_colors
                            .into_iter()
                            .map(|color| view().flex_1().h(px(5.)).rounded_full().bg(color)),
                    ),
            )
        })
        .child(
            text("·")
                .text_size(px(ui_px))
                .text_color(theme.text_faint)
                .flex_shrink_0(),
        )
        .child(
            text(SharedString::from(summary.summary_text.clone()))
                .flex_1()
                .min_w(px(0.))
                .text_size(px(ui_px))
                .line_height(px(ui_lh))
                .text_color(theme.text_muted)
                .truncate(),
        )
        .child(render_card_svg(
            if expanded {
                CardIcon::ChevronUp
            } else {
                CardIcon::ChevronDown
            },
            14.0,
            theme.text_muted,
        ));

    let header = if let Some(toggle) = on_toggle_expand {
        with_neutral_focus(
            header_base
                .cursor_pointer()
                .hover(move |s| s.bg(hover_bg))
                .active(move |s| s.bg(active_bg))
                .on_press(move || toggle()),
            theme,
        )
        .into_element()
    } else {
        header_base.into_element()
    };

    let steps_list = if expanded {
        let rows: Vec<AnyElement> = plan
            .entries
            .iter()
            .enumerate()
            .map(|(idx, entry)| {
                let (check_bg, check_border, check_icon, icon_color, text_color) =
                    match entry.status {
                        AgyPlanStepStatus::Completed => (
                            theme.signal_success.opacity(0.14),
                            theme.signal_success.opacity(0.42),
                            Some(CardIcon::Check),
                            theme.good_ink,
                            theme.text_muted,
                        ),
                        AgyPlanStepStatus::InProgress => (
                            theme.signal_running.opacity(0.14),
                            theme.signal_running.opacity(0.48),
                            Some(CardIcon::CircleDot),
                            theme.signal_running,
                            theme.text,
                        ),
                        AgyPlanStepStatus::Failed => (
                            theme.signal_error.opacity(0.14),
                            theme.signal_error.opacity(0.45),
                            Some(CardIcon::X),
                            theme.signal_error_ink,
                            theme.signal_error_ink,
                        ),
                        AgyPlanStepStatus::Skipped => (
                            theme.inset,
                            theme.line,
                            Some(CardIcon::X),
                            theme.text_faint,
                            theme.text_faint,
                        ),
                        AgyPlanStepStatus::Pending => (
                            transparent_black(),
                            theme.line_strong,
                            None,
                            theme.text_faint,
                            theme.text,
                        ),
                    };
                let status_tag = match entry.status {
                    AgyPlanStepStatus::InProgress => Some(("进行中", theme.signal_running_ink)),
                    AgyPlanStepStatus::Failed => Some(("失败", theme.signal_error_ink)),
                    AgyPlanStepStatus::Skipped => Some(("已跳过", theme.text_faint)),
                    AgyPlanStepStatus::Completed | AgyPlanStepStatus::Pending => None,
                };
                view()
                    .test_id(&format!("plan-step-{plan_key}-{idx}"))
                    .w_full()
                    .py(px(4.))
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
                            .gap(px(9.))
                            .child(
                                view()
                                    .size(px(18.))
                                    .flex_shrink_0()
                                    .rounded(px(5.))
                                    .bg(check_bg)
                                    .border_1()
                                    .border_color(check_border)
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .when_some(check_icon, |box_el, icon| {
                                        box_el.child(render_card_svg(icon, 12.0, icon_color))
                                    }),
                            )
                            .child(
                                text(SharedString::from(entry.content.clone()))
                                    .flex_1()
                                    .min_w(px(0.))
                                    .text_size(px(ui_px))
                                    .line_height(px(ui_lh))
                                    .text_color(text_color),
                            ),
                    )
                    .when_some(status_tag, |row, (label, color)| {
                        row.child(
                            text(label)
                                .text_size(px(ui_px))
                                .line_height(px(ui_lh))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(color)
                                .flex_shrink_0(),
                        )
                    })
                    .into_element()
            })
            .collect();

        Some(
            scroll()
                .test_id(&format!("plan-steps-{plan_key}"))
                .w_full()
                .max_h(px(220.))
                .border_t_1()
                .border_color(theme.line_subtle)
                .child(
                    view()
                        .w_full()
                        .px(px(12.))
                        .py(px(6.))
                        .flex()
                        .flex_col()
                        .gap(px(4.))
                        .children(rows),
                )
                .into_element(),
        )
    } else {
        None
    };

    view()
        .test_id(&format!("plan-card-{plan_key}"))
        .w_full()
        .rounded(px(9.))
        .bg(theme.panel)
        .border_1()
        .border_color(theme.line)
        .overflow_hidden()
        .flex()
        .flex_col()
        .child(header)
        .when_some(steps_list, |card, list| card.child(list))
        .into_element()
}
