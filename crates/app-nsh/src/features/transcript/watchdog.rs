//! Scheme C compact inline watchdog timeline, recovery convergence divider, and high-priority
//! scrolled-away floating tail bubble (`WO-121` / `WO-207`).

use std::collections::HashSet;
use std::mem::Discriminant;
use std::time::{Duration, Instant};

use nsh_core::prelude::*;
use workbench_core::command::UiCommand;
use workbench_core::theme::SignalPriority;
use workbench_core::watch::{WatchdogAlertEntry, WatchdogEntryPhase};

use crate::contracts::{FeatureCtx, UiIntent};
use crate::theme::NshTheme;

/// Total duration (seconds) of the anti-false-positive observation window shown in Scheme C.
pub const WATCHDOG_OBSERVATION_WINDOW_SECS: u64 = 30;
/// Auto-fade / expiry lifetime for the pure in-memory recovery convergence notice (`WO-121`).
pub const WATCHDOG_RECOVERED_NOTICE_TTL: Duration = Duration::from_secs(8);

/// Pure UI in-memory notice recorded when an `Observing` or `Judging` watchdog alert disappears
/// naturally without being manually ignored or escalating to `Terminated`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WatchdogRecoveredNotice {
    pub thread_id: String,
    pub title: String,
    pub stalled_secs: u64,
    pub recovered_at: Instant,
}

impl WatchdogRecoveredNotice {
    pub fn is_expired(&self, now: Instant) -> bool {
        now.saturating_duration_since(self.recovered_at) >= WATCHDOG_RECOVERED_NOTICE_TTL
    }
}

/// Visual state of a single step node in the Scheme C horizontal timeline.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TimelineStepState {
    Done,
    Active,
    Pending,
    Error,
}

/// Pure projection of one step in the Scheme C horizontal timeline.
#[derive(Debug, Clone, PartialEq)]
pub struct TimelineStepSpec {
    pub label: String,
    pub state: TimelineStepState,
    pub progress_ratio: Option<f32>,
}

/// Pure decision for the bottom-center floating tail bubble above the composer dock (`WO-121`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FloatingTailBubble {
    None,
    WatchdogAlert {
        tone: SignalPriority,
        label: String,
        count: usize,
    },
    JumpToBottom {
        label: String,
    },
}

pub fn display_alert_title(alert: &WatchdogAlertEntry) -> &str {
    let trimmed = alert.title.trim();
    if trimmed.is_empty() {
        alert.thread_id.as_str()
    } else {
        trimmed
    }
}

pub fn truncate_chars(text: &str, max_chars: usize) -> String {
    if max_chars == 0 {
        return String::new();
    }
    let mut chars = text.chars();
    let prefix: String = chars.by_ref().take(max_chars).collect();
    if chars.next().is_some() {
        format!("{prefix}…")
    } else {
        prefix
    }
}

pub const fn alert_signal_priority(phase: &WatchdogEntryPhase) -> SignalPriority {
    match phase {
        WatchdogEntryPhase::Terminated => SignalPriority::Error,
        WatchdogEntryPhase::Observing { .. }
        | WatchdogEntryPhase::Judging
        | WatchdogEntryPhase::ParentWakeAttempted => SignalPriority::Pending,
    }
}

pub fn alerts_overall_priority(alerts: &[WatchdogAlertEntry]) -> SignalPriority {
    if alerts
        .iter()
        .any(|alert| matches!(alert.phase, WatchdogEntryPhase::Terminated))
    {
        SignalPriority::Error
    } else {
        SignalPriority::Pending
    }
}

pub const fn phase_header_label(phase: &WatchdogEntryPhase) -> &'static str {
    match phase {
        WatchdogEntryPhase::Observing { .. } => "防误杀观察中",
        WatchdogEntryPhase::Judging => "模型复核中",
        WatchdogEntryPhase::Terminated => "已确认卡死·已终止",
        WatchdogEntryPhase::ParentWakeAttempted => "主会话已尝试唤醒",
    }
}

pub fn phase_compact_label(phase: &WatchdogEntryPhase) -> String {
    match phase {
        WatchdogEntryPhase::Observing { remaining_secs } => format!("观察 {remaining_secs}s"),
        WatchdogEntryPhase::Judging => "复核中".to_string(),
        WatchdogEntryPhase::Terminated => "已终止".to_string(),
        WatchdogEntryPhase::ParentWakeAttempted => "已唤醒".to_string(),
    }
}

pub fn build_timeline_steps(phase: &WatchdogEntryPhase) -> Vec<TimelineStepSpec> {
    match phase {
        WatchdogEntryPhase::Observing { remaining_secs } => {
            let clamped = (*remaining_secs).min(WATCHDOG_OBSERVATION_WINDOW_SECS);
            let ratio = (clamped as f32) / (WATCHDOG_OBSERVATION_WINDOW_SECS as f32);
            vec![
                TimelineStepSpec {
                    label: "60s 无输出".to_string(),
                    state: TimelineStepState::Done,
                    progress_ratio: None,
                },
                TimelineStepSpec {
                    label: format!("观察窗 {remaining_secs}s"),
                    state: TimelineStepState::Active,
                    progress_ratio: Some(ratio.clamp(0.0, 1.0)),
                },
                TimelineStepSpec {
                    label: "模型复核".to_string(),
                    state: TimelineStepState::Pending,
                    progress_ratio: None,
                },
                TimelineStepSpec {
                    label: "自动终止".to_string(),
                    state: TimelineStepState::Pending,
                    progress_ratio: None,
                },
            ]
        }
        WatchdogEntryPhase::Judging => vec![
            TimelineStepSpec {
                label: "60s 无输出".to_string(),
                state: TimelineStepState::Done,
                progress_ratio: None,
            },
            TimelineStepSpec {
                label: "观察窗 30s".to_string(),
                state: TimelineStepState::Done,
                progress_ratio: None,
            },
            TimelineStepSpec {
                label: "模型复核中".to_string(),
                state: TimelineStepState::Active,
                progress_ratio: None,
            },
            TimelineStepSpec {
                label: "自动终止".to_string(),
                state: TimelineStepState::Pending,
                progress_ratio: None,
            },
        ],
        WatchdogEntryPhase::Terminated => vec![
            TimelineStepSpec {
                label: "60s 无输出".to_string(),
                state: TimelineStepState::Done,
                progress_ratio: None,
            },
            TimelineStepSpec {
                label: "观察窗 30s".to_string(),
                state: TimelineStepState::Done,
                progress_ratio: None,
            },
            TimelineStepSpec {
                label: "复核：卡死".to_string(),
                state: TimelineStepState::Done,
                progress_ratio: None,
            },
            TimelineStepSpec {
                label: "已终止".to_string(),
                state: TimelineStepState::Error,
                progress_ratio: None,
            },
        ],
        WatchdogEntryPhase::ParentWakeAttempted => vec![
            TimelineStepSpec {
                label: "60s 无输出".to_string(),
                state: TimelineStepState::Done,
                progress_ratio: None,
            },
            TimelineStepSpec {
                label: "观察窗".to_string(),
                state: TimelineStepState::Done,
                progress_ratio: None,
            },
            TimelineStepSpec {
                label: "已尝试唤醒主会话".to_string(),
                state: TimelineStepState::Active,
                progress_ratio: None,
            },
        ],
    }
}

pub const fn build_mini_phase_dots(phase: &WatchdogEntryPhase) -> [TimelineStepState; 4] {
    match phase {
        WatchdogEntryPhase::Observing { .. } => [
            TimelineStepState::Done,
            TimelineStepState::Active,
            TimelineStepState::Pending,
            TimelineStepState::Pending,
        ],
        WatchdogEntryPhase::Judging => [
            TimelineStepState::Done,
            TimelineStepState::Done,
            TimelineStepState::Active,
            TimelineStepState::Pending,
        ],
        WatchdogEntryPhase::Terminated => [
            TimelineStepState::Done,
            TimelineStepState::Done,
            TimelineStepState::Done,
            TimelineStepState::Error,
        ],
        WatchdogEntryPhase::ParentWakeAttempted => [
            TimelineStepState::Done,
            TimelineStepState::Done,
            TimelineStepState::Active,
            TimelineStepState::Pending,
        ],
    }
}

pub fn format_multi_alert_summary(alerts: &[WatchdogAlertEntry]) -> String {
    let terminated_count = alerts
        .iter()
        .filter(|alert| matches!(alert.phase, WatchdogEntryPhase::Terminated))
        .count();
    let active_count = alerts.len().saturating_sub(terminated_count);
    match (terminated_count, active_count) {
        (t, a) if t > 0 && a > 0 => format!("{t} 已终止 · {a} 观察/复核中"),
        (t, 0) if t > 0 => format!("{t} 已终止"),
        (0, a) if a > 0 => format!("{a} 观察/复核中"),
        _ => String::new(),
    }
}

pub fn detect_watchdog_recovered_notice(
    prev_alerts: &[WatchdogAlertEntry],
    next_alerts: &[WatchdogAlertEntry],
    ignored: &HashSet<(String, Discriminant<WatchdogEntryPhase>)>,
    now: Instant,
) -> Option<WatchdogRecoveredNotice> {
    for prev in prev_alerts {
        if !matches!(
            prev.phase,
            WatchdogEntryPhase::Observing { .. } | WatchdogEntryPhase::Judging
        ) {
            continue;
        }
        let was_ignored =
            ignored.contains(&(prev.thread_id.clone(), std::mem::discriminant(&prev.phase)));
        if was_ignored {
            continue;
        }
        let still_present = next_alerts
            .iter()
            .any(|next| next.thread_id == prev.thread_id);
        if !still_present {
            return Some(WatchdogRecoveredNotice {
                thread_id: prev.thread_id.clone(),
                title: display_alert_title(prev).to_string(),
                stalled_secs: prev.stalled_secs,
                recovered_at: now,
            });
        }
    }
    None
}

/// Resolves which floating bubble (if any) renders at the bottom center of the transcript viewport.
pub fn resolve_floating_tail_bubble(
    visible_alerts: &[WatchdogAlertEntry],
    show_jump_to_bottom: bool,
    jump_to_bottom_label: &str,
) -> FloatingTailBubble {
    if !show_jump_to_bottom {
        return FloatingTailBubble::None;
    }
    if visible_alerts.is_empty() {
        return FloatingTailBubble::JumpToBottom {
            label: jump_to_bottom_label.to_string(),
        };
    }

    let count = visible_alerts.len();
    let tone = alerts_overall_priority(visible_alerts);
    let label = if count == 1 {
        let alert = &visible_alerts[0];
        let short_title = truncate_chars(display_alert_title(alert), 14);
        match alert.phase {
            WatchdogEntryPhase::Observing { remaining_secs } => {
                format!("看门狗 · {short_title} 观察中 {remaining_secs}s")
            }
            WatchdogEntryPhase::Judging => {
                format!("看门狗 · {short_title} 模型复核中")
            }
            WatchdogEntryPhase::Terminated => {
                format!("看门狗 · {short_title} 已确认卡死")
            }
            WatchdogEntryPhase::ParentWakeAttempted => {
                format!("看门狗 · {short_title} 已尝试唤醒")
            }
        }
    } else {
        let term_count = visible_alerts
            .iter()
            .filter(|alert| matches!(alert.phase, WatchdogEntryPhase::Terminated))
            .count();
        if term_count > 0 {
            format!("看门狗 · {count} 个告警（{term_count} 已终止）")
        } else {
            format!("看门狗 · {count} 个子会话需关注")
        }
    };

    FloatingTailBubble::WatchdogAlert { tone, label, count }
}

/// Renders the Scheme C compact inline watchdog timeline or recovery convergence divider (`>= 15px`).
#[allow(clippy::too_many_arguments)]
pub fn render_watchdog_inline_timeline(
    cx: &FeatureCtx,
    theme: &NshTheme,
    visible_alerts: &[WatchdogAlertEntry],
    expanded_alert_ids: &HashSet<String>,
    recovered_notice: Option<&WatchdogRecoveredNotice>,
    active_thread_id: Option<&str>,
    on_toggle_expand: impl Fn(String) + Clone + 'static,
    on_ignore: impl Fn(String, WatchdogEntryPhase) + Clone + 'static,
) -> Option<AnyElement> {
    if !visible_alerts.is_empty() {
        if visible_alerts.len() == 1 {
            return Some(render_single_alert_timeline(
                cx,
                theme,
                &visible_alerts[0],
                expanded_alert_ids.contains(&visible_alerts[0].thread_id),
                active_thread_id,
                on_toggle_expand,
                on_ignore,
            ));
        }
        return Some(render_multi_alert_timeline(
            cx,
            theme,
            visible_alerts,
            active_thread_id,
            on_ignore,
        ));
    }

    let notice = recovered_notice.filter(|n| !n.is_expired(Instant::now()))?;
    Some(render_recovered_divider(theme, notice))
}

fn render_single_alert_timeline(
    cx: &FeatureCtx,
    theme: &NshTheme,
    alert: &WatchdogAlertEntry,
    expanded: bool,
    active_thread_id: Option<&str>,
    on_toggle_expand: impl Fn(String) + 'static,
    on_ignore: impl Fn(String, WatchdogEntryPhase) + 'static,
) -> AnyElement {
    let ui_font = px(theme.typo.ui_sm_size.max(15.0));
    let code_font = px(theme.typo.code_size.max(13.0));
    let priority = alert_signal_priority(&alert.phase);
    let sig = theme.signal(priority);
    let pending_sig = theme.signal(SignalPriority::Pending);
    let error_sig = theme.signal(SignalPriority::Error);
    let terminated = matches!(alert.phase, WatchdogEntryPhase::Terminated);
    let is_current_thread = active_thread_id == Some(alert.thread_id.as_str());
    let title = display_alert_title(alert);
    let subject_prefix = if alert.is_parent {
        "主会话"
    } else {
        "子会话"
    };
    let steps = build_timeline_steps(&alert.phase);
    let detail_trimmed = alert.detail.trim();
    let show_detail = terminated || !detail_trimmed.is_empty();
    let summary_text = if !detail_trimmed.is_empty() {
        detail_trimmed.to_string()
    } else {
        "看门狗已自动终止该静默会话".to_string()
    };
    let hover_bg = theme.hover;

    let mut steps_row = view()
        .flex()
        .flex_row()
        .flex_wrap()
        .items_center()
        .gap(px(6.));
    for (idx, step) in steps.iter().enumerate() {
        let dot = match step.state {
            TimelineStepState::Done => view().size(px(8.)).rounded_full().bg(theme.text_muted),
            TimelineStepState::Active => view().size(px(8.)).rounded_full().bg(pending_sig.dot),
            TimelineStepState::Error => view().size(px(8.)).rounded_full().bg(error_sig.dot),
            TimelineStepState::Pending => view()
                .size(px(8.))
                .rounded_full()
                .border_1()
                .border_color(theme.line_strong),
        };
        let label_color = match step.state {
            TimelineStepState::Done => theme.text_muted,
            TimelineStepState::Active => pending_sig.ink,
            TimelineStepState::Error => error_sig.ink,
            TimelineStepState::Pending => theme.text_faint,
        };
        let step_el = view()
            .flex()
            .flex_row()
            .items_center()
            .gap(px(6.))
            .child(dot)
            .child(
                text(SharedString::from(step.label.clone()))
                    .text_size(ui_font)
                    .text_color(label_color),
            )
            .when_some(step.progress_ratio, |row, ratio| {
                let fill_px = (46.0 * ratio.clamp(0.0, 1.0)).round();
                row.child(
                    view()
                        .w(px(46.))
                        .h(px(3.))
                        .rounded(px(2.))
                        .bg(pending_sig.border)
                        .overflow_hidden()
                        .child(view().h_full().w(px(fill_px)).bg(pending_sig.dot)),
                )
            });
        steps_row = steps_row.child(step_el);
        if let Some(next_step) = steps.get(idx + 1) {
            let line_on = matches!(step.state, TimelineStepState::Done)
                && !matches!(next_step.state, TimelineStepState::Pending);
            steps_row = steps_row.child(view().w(px(18.)).h(px(1.)).bg(if line_on {
                theme.text_muted
            } else {
                theme.line_strong
            }));
        }
    }

    let expand_tid = alert.thread_id.clone();
    let view_tid = alert.thread_id.clone();
    let view_cx = cx.clone();
    let stop_tid = alert.thread_id.clone();
    let stop_cx = cx.clone();
    let ignore_tid = alert.thread_id.clone();
    let ignore_phase = alert.phase.clone();
    let ignore_cx = cx.clone();
    let err_bg = error_sig.bg;

    let mut card = view()
        .test_id(&format!("watchdog-inline-single-{}", alert.thread_id))
        .w_full()
        .border_l(px(2.))
        .border_color(sig.border)
        .pl(px(14.))
        .py(px(6.))
        .flex()
        .flex_col()
        .gap(px(8.))
        .child(
            view()
                .flex()
                .flex_row()
                .flex_wrap()
                .items_center()
                .gap(px(8.))
                .child(view().size(px(7.)).rounded_full().bg(sig.dot))
                .child(
                    text(SharedString::from(format!(
                        "{subject_prefix}「{title}」{}",
                        phase_header_label(&alert.phase)
                    )))
                    .text_size(ui_font)
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(theme.text),
                )
                .child(
                    text(SharedString::from(format!(
                        "已静默 {}s",
                        alert.stalled_secs
                    )))
                    .text_size(ui_font)
                    .text_color(theme.text_faint),
                ),
        )
        .child(steps_row);

    if show_detail {
        let full_detail = if detail_trimmed.is_empty() {
            "无额外诊断明细".to_string()
        } else {
            detail_trimmed.to_string()
        };
        card = card.child(
            view()
                .w_full()
                .flex()
                .flex_row()
                .items_center()
                .justify_between()
                .gap(px(8.))
                .child(
                    text(SharedString::from(summary_text))
                        .text_size(ui_font)
                        .text_color(theme.text_muted),
                )
                .child(
                    view()
                        .test_id(&format!("watchdog-detail-toggle-{}", alert.thread_id))
                        .px(px(8.))
                        .py(px(2.))
                        .rounded(theme.r_control)
                        .cursor_pointer()
                        .hover(move |s| s.bg(hover_bg))
                        .on_press(move || on_toggle_expand(expand_tid.clone()))
                        .child(
                            text(if expanded { "收起" } else { "详情" })
                                .text_size(ui_font)
                                .text_color(theme.text_muted),
                        ),
                ),
        );
        if expanded {
            let mut diag_box = view()
                .test_id(&format!("watchdog-detail-box-{}", alert.thread_id))
                .w_full()
                .p(px(10.))
                .rounded(theme.r_control)
                .bg(theme.inset)
                .border_1()
                .border_color(theme.line)
                .flex()
                .flex_col()
                .gap(px(4.))
                .child(render_diag_row(
                    theme,
                    "诊断详情",
                    &full_detail,
                    false,
                    ui_font,
                    code_font,
                ))
                .child(render_diag_row(
                    theme,
                    "目标会话",
                    &alert.thread_id,
                    true,
                    ui_font,
                    code_font,
                ));
            if let Some(pid) = alert.parent_thread_id.as_deref() {
                diag_box = diag_box.child(render_diag_row(
                    theme,
                    "所属主会话",
                    pid,
                    true,
                    ui_font,
                    code_font,
                ));
            }
            diag_box = diag_box.child(render_diag_row(
                theme,
                "静默时长",
                &format!("{}s", alert.stalled_secs),
                false,
                ui_font,
                code_font,
            ));
            card = card.child(diag_box);
        }
    }

    let mut actions = view()
        .flex()
        .flex_row()
        .flex_wrap()
        .items_center()
        .gap(px(8.));

    if is_current_thread {
        actions = actions.child(
            view()
                .test_id(&format!("watchdog-view-current-{}", alert.thread_id))
                .px(px(8.))
                .py(px(2.))
                .child(
                    text("当前会话")
                        .text_size(ui_font)
                        .text_color(theme.disabled_text_color()),
                ),
        );
    } else {
        actions = actions.child(
            view()
                .test_id(&format!("watchdog-view-{}", alert.thread_id))
                .px(px(8.))
                .py(px(2.))
                .rounded(theme.r_control)
                .cursor_pointer()
                .hover(move |s| s.bg(hover_bg))
                .on_press(move || {
                    view_cx.dispatch(UiIntent::SelectThread {
                        host_id: None,
                        shared_workspace_id: None,
                        thread_id: view_tid.clone(),
                        target_seq: None,
                    });
                })
                .child(text("查看").text_size(ui_font).text_color(theme.text_muted)),
        );
    }

    if !terminated {
        actions = actions.child(
            view()
                .test_id(&format!("watchdog-stop-{}", alert.thread_id))
                .px(px(8.))
                .py(px(2.))
                .rounded(theme.r_control)
                .cursor_pointer()
                .hover(move |s| s.bg(err_bg))
                .on_press(move || {
                    stop_cx.dispatch(UiIntent::DispatchCore(Box::new(UiCommand::StopTurn {
                        thread_id: stop_tid.clone(),
                    })));
                })
                .child(text("终止").text_size(ui_font).text_color(error_sig.ink)),
        );
    }

    actions = actions.child(
        view()
            .test_id(&format!("watchdog-ignore-{}", alert.thread_id))
            .px(px(8.))
            .py(px(2.))
            .rounded(theme.r_control)
            .cursor_pointer()
            .hover(move |s| s.bg(hover_bg))
            .on_press(move || {
                on_ignore(ignore_tid.clone(), ignore_phase.clone());
                ignore_cx.dispatch(UiIntent::DispatchCore(Box::new(
                    UiCommand::DismissWatchdogAlert {
                        thread_id: ignore_tid.clone(),
                    },
                )));
            })
            .child(text("忽略").text_size(ui_font).text_color(theme.text_faint)),
    );

    card.child(actions).into_element()
}

fn render_multi_alert_timeline(
    cx: &FeatureCtx,
    theme: &NshTheme,
    alerts: &[WatchdogAlertEntry],
    active_thread_id: Option<&str>,
    on_ignore: impl Fn(String, WatchdogEntryPhase) + Clone + 'static,
) -> AnyElement {
    let ui_font = px(theme.typo.ui_sm_size.max(15.0));
    let priority = alerts_overall_priority(alerts);
    let sig = theme.signal(priority);
    let pending_sig = theme.signal(SignalPriority::Pending);
    let error_sig = theme.signal(SignalPriority::Error);
    let hover_bg = theme.hover;
    let summary = format_multi_alert_summary(alerts);

    let mut col = view()
        .test_id("watchdog-inline-multi")
        .w_full()
        .border_l(px(2.))
        .border_color(sig.border)
        .pl(px(14.))
        .py(px(6.))
        .flex()
        .flex_col()
        .gap(px(6.))
        .child(
            view()
                .flex()
                .flex_row()
                .flex_wrap()
                .items_center()
                .gap(px(8.))
                .child(view().size(px(7.)).rounded_full().bg(sig.dot))
                .child(
                    text(SharedString::from(format!(
                        "看门狗 · {} 个告警",
                        alerts.len()
                    )))
                    .text_size(ui_font)
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(theme.text),
                )
                .child(
                    text(SharedString::from(summary))
                        .text_size(ui_font)
                        .text_color(theme.text_muted),
                ),
        );

    for alert in alerts {
        let row_sig = theme.signal(alert_signal_priority(&alert.phase));
        let dots = build_mini_phase_dots(&alert.phase);
        let is_current = active_thread_id == Some(alert.thread_id.as_str());
        let view_tid = alert.thread_id.clone();
        let view_cx = cx.clone();
        let ignore_tid = alert.thread_id.clone();
        let ignore_phase = alert.phase.clone();
        let ignore_fn = on_ignore.clone();
        let ignore_cx = cx.clone();

        let mut dot_strip = view().flex().flex_row().items_center().gap(px(3.));
        for st in dots {
            let dot = match st {
                TimelineStepState::Done => view().size(px(6.)).rounded_full().bg(theme.text_muted),
                TimelineStepState::Active => view().size(px(6.)).rounded_full().bg(pending_sig.dot),
                TimelineStepState::Error => view().size(px(6.)).rounded_full().bg(error_sig.dot),
                TimelineStepState::Pending => view()
                    .size(px(6.))
                    .rounded_full()
                    .border_1()
                    .border_color(theme.line_strong),
            };
            dot_strip = dot_strip.child(dot);
        }

        let row = view()
            .test_id(&format!("watchdog-multi-row-{}", alert.thread_id))
            .w_full()
            .flex()
            .flex_row()
            .flex_wrap()
            .items_center()
            .justify_between()
            .gap(px(8.))
            .child(
                view()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(8.))
                    .child(dot_strip)
                    .child(
                        text(SharedString::from(display_alert_title(alert).to_owned()))
                            .text_size(ui_font)
                            .text_color(theme.text),
                    )
                    .child(
                        text(SharedString::from(phase_compact_label(&alert.phase)))
                            .text_size(ui_font)
                            .text_color(row_sig.ink),
                    ),
            )
            .child(
                view()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(6.))
                    .when(!is_current, |r| {
                        r.child(
                            view()
                                .px(px(8.))
                                .py(px(2.))
                                .rounded(theme.r_control)
                                .cursor_pointer()
                                .hover(move |s| s.bg(hover_bg))
                                .on_press(move || {
                                    view_cx.dispatch(UiIntent::SelectThread {
                                        host_id: None,
                                        shared_workspace_id: None,
                                        thread_id: view_tid.clone(),
                                        target_seq: None,
                                    });
                                })
                                .child(
                                    text("查看").text_size(ui_font).text_color(theme.text_muted),
                                ),
                        )
                    })
                    .child(
                        view()
                            .px(px(8.))
                            .py(px(2.))
                            .rounded(theme.r_control)
                            .cursor_pointer()
                            .hover(move |s| s.bg(hover_bg))
                            .on_press(move || {
                                ignore_fn(ignore_tid.clone(), ignore_phase.clone());
                                ignore_cx.dispatch(UiIntent::DispatchCore(Box::new(
                                    UiCommand::DismissWatchdogAlert {
                                        thread_id: ignore_tid.clone(),
                                    },
                                )));
                            })
                            .child(text("忽略").text_size(ui_font).text_color(theme.text_faint)),
                    ),
            );
        col = col.child(row);
    }

    col.into_element()
}

fn render_recovered_divider(theme: &NshTheme, notice: &WatchdogRecoveredNotice) -> AnyElement {
    let ui_font = px(theme.typo.ui_sm_size.max(15.0));
    let good_sig = theme.signal(SignalPriority::Success);
    view()
        .test_id("watchdog-recovered-divider")
        .w_full()
        .py(px(6.))
        .flex()
        .flex_row()
        .items_center()
        .gap(px(8.))
        .child(view().flex_1().h(px(1.)).bg(theme.line))
        .child(view().size(px(6.)).rounded_full().bg(good_sig.dot))
        .child(
            text(SharedString::from(format!(
                "「{}」已恢复活跃（原静默 {}s）",
                truncate_chars(&notice.title, 20),
                notice.stalled_secs
            )))
            .text_size(ui_font)
            .text_color(good_sig.ink),
        )
        .child(view().flex_1().h(px(1.)).bg(theme.line))
        .into_element()
}

fn render_diag_row(
    theme: &NshTheme,
    label: &str,
    value: &str,
    mono: bool,
    ui_font: Points,
    code_font: Points,
) -> AnyElement {
    let val_el = if mono {
        text(SharedString::from(value.to_owned()))
            .font_family(theme.fonts.mono_stack.clone())
            .text_size(code_font)
            .text_color(theme.text)
    } else {
        text(SharedString::from(value.to_owned()))
            .text_size(ui_font)
            .text_color(theme.text)
    };
    view()
        .w_full()
        .flex()
        .flex_row()
        .items_start()
        .gap(px(8.))
        .child(
            text(SharedString::from(format!("{label}：")))
                .text_size(ui_font)
                .text_color(theme.text_faint),
        )
        .child(val_el)
        .into_element()
}
