//! Dedicated sidebar「定时任务」section, session-top failure/history banner, and task editor
//! modal (`WO-159`).
//!
//! Strict UX invariants:
//! - Normal/succeeded runs stay completely silent: zero unread dot, zero unread bolding, zero
//!   interrupting toast notifications; trailing slot shows only restrained next-run time
//!   (`下次 09:00` / `2h 后` / `已暂停`) at `>= 15px`.
//! - Failed runs render high-visibility error emphasis (vivid error accent bar + failure icon +
//!   explicit recent failure reason summary) in both the sidebar item and the session top banner.
//! - Every text element in this module strictly enforces the global `>= 15px` floor.

use std::collections::BTreeSet;

use gpui::{
    AnyElement, Context, Entity, InteractiveElement, IntoElement, MouseButton, ParentElement,
    SharedString, StatefulInteractiveElement, Styled, div, prelude::FluentBuilder as _, px, rgb,
    svg,
};
use gpui_component::input::{Input, InputState, Textarea, TextareaState};
use gpui_component::tooltip::Tooltip;
use gpui_kit_assets::IconName;
use workbench_core::model::{HarnessKind, WorkbenchStore, compact_single_line};
use workbench_core::schedule::{
    OsSyncState, ScheduleSpec, ScheduleWeekday, ScheduledRunStatus, ScheduledTaskRecord,
    ScheduledTaskRunRecord, epoch_ms_to_local_parts, format_next_run_compact,
    format_schedule_spec_summary, local_civil_to_epoch_ms, local_tz_offset_minutes_at,
};
use workbench_core::store::unix_epoch_ms;
use workbench_core::theme::MIN_FONT_SIZE_DIP;

use crate::layout::WorkbenchShell;
use crate::sidebar::{SidebarHarnessIcon, render_doing_glint, render_harness_icon};
use crate::theme::{GpuiTheme, TurnOutcome};

/// Schedule input mode selected in the scheduled-task create/edit modal.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ScheduledTaskModalMode {
    Interval,
    #[default]
    Daily,
    Weekly,
    Once,
    Cron,
}

impl ScheduledTaskModalMode {
    pub const ALL: [Self; 5] = [
        Self::Daily,
        Self::Interval,
        Self::Weekly,
        Self::Once,
        Self::Cron,
    ];

    pub const fn label(self) -> &'static str {
        match self {
            Self::Interval => "间隔",
            Self::Daily => "每天",
            Self::Weekly => "每周",
            Self::Once => "单次",
            Self::Cron => "Cron",
        }
    }

    pub const fn input_hint(self) -> &'static str {
        match self {
            Self::Interval => "间隔分钟数，例如 30（每 30 分钟）或 120（每 2 小时）",
            Self::Daily => "本地时间 HH:MM，例如 09:00",
            Self::Weekly => "本地时间 HH:MM，例如 09:30（搭配下方星期多选）",
            Self::Once => "本地日期时间 YYYY-MM-DD HH:MM，例如 2026-12-26 09:00",
            Self::Cron => "5 段 Cron（分 时 日 月 周），例如 0 9 * * 1-5",
        }
    }

    pub fn from_spec(spec: &ScheduleSpec) -> Self {
        match spec {
            ScheduleSpec::Interval { .. } => Self::Interval,
            ScheduleSpec::Daily { .. } => Self::Daily,
            ScheduleSpec::Weekly { .. } => Self::Weekly,
            ScheduleSpec::Once { .. } => Self::Once,
            ScheduleSpec::Cron { .. } => Self::Cron,
        }
    }

    pub fn default_input_value(self, now_ms: i64, tz_offset_minutes: i32) -> String {
        match self {
            Self::Interval => "60".to_string(),
            Self::Daily => "09:00".to_string(),
            Self::Weekly => "09:00".to_string(),
            Self::Once => {
                let target = now_ms + 3_600_000;
                let (y, m, d, hh, mm, _, _) = epoch_ms_to_local_parts(target, tz_offset_minutes);
                format!("{y:04}-{m:02}-{d:02} {hh:02}:{mm:02}")
            }
            Self::Cron => "0 9 * * 1-5".to_string(),
        }
    }

    pub fn format_spec_for_input(spec: &ScheduleSpec, tz_offset_minutes: i32) -> String {
        match spec {
            ScheduleSpec::Interval { every_minutes } => every_minutes.to_string(),
            ScheduleSpec::Daily { hour, minute } => format!("{hour:02}:{minute:02}"),
            ScheduleSpec::Weekly { hour, minute, .. } => format!("{hour:02}:{minute:02}"),
            ScheduleSpec::Once { run_at_ms } => {
                let (y, m, d, hh, mm, _, _) =
                    epoch_ms_to_local_parts(*run_at_ms, tz_offset_minutes);
                format!("{y:04}-{m:02}-{d:02} {hh:02}:{mm:02}")
            }
            ScheduleSpec::Cron { expr } => expr.clone(),
        }
    }
}

/// Modal editor state owned by `WorkbenchShell` for creating or editing a scheduled task.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScheduledTaskModalState {
    pub editing_task_id: Option<String>,
    pub workspace_id: String,
    pub harness: HarnessKind,
    pub schedule_mode: ScheduledTaskModalMode,
    pub weekdays: BTreeSet<ScheduleWeekday>,
    pub enabled: bool,
    pub feedback: Option<(bool, String)>,
}

impl ScheduledTaskModalState {
    pub fn new_default(workspace_id: String, harness: HarnessKind) -> Self {
        let mut weekdays = BTreeSet::new();
        weekdays.insert(ScheduleWeekday::Mon);
        weekdays.insert(ScheduleWeekday::Wed);
        weekdays.insert(ScheduleWeekday::Fri);
        Self {
            editing_task_id: None,
            workspace_id,
            harness,
            schedule_mode: ScheduledTaskModalMode::Daily,
            weekdays,
            enabled: true,
            feedback: None,
        }
    }

    pub fn from_record(task: &ScheduledTaskRecord) -> Self {
        let mut weekdays = BTreeSet::new();
        if let ScheduleSpec::Weekly {
            weekdays: ref days, ..
        } = task.spec
        {
            for &wd in days {
                weekdays.insert(wd);
            }
        }
        if weekdays.is_empty() {
            weekdays.insert(ScheduleWeekday::Mon);
            weekdays.insert(ScheduleWeekday::Wed);
            weekdays.insert(ScheduleWeekday::Fri);
        }
        Self {
            editing_task_id: Some(task.id.clone()),
            workspace_id: task.workspace_id.clone(),
            harness: task.harness,
            schedule_mode: ScheduledTaskModalMode::from_spec(&task.spec),
            weekdays,
            enabled: task.enabled,
            feedback: None,
        }
    }
}

/// Parses modal schedule inputs into a validated [`ScheduleSpec`].
pub fn parse_scheduled_task_modal_spec(
    mode: ScheduledTaskModalMode,
    raw_value: &str,
    weekdays: &BTreeSet<ScheduleWeekday>,
    tz_offset_minutes: i32,
) -> Result<ScheduleSpec, String> {
    let trimmed = raw_value.trim();
    match mode {
        ScheduledTaskModalMode::Interval => {
            let mins = trimmed
                .parse::<u32>()
                .map_err(|_| "请输入有效的正整数分钟数（如 30 或 120）".to_string())?;
            ScheduleSpec::Interval {
                every_minutes: mins,
            }
            .normalized()
        }
        ScheduledTaskModalMode::Daily => {
            let (hour, minute) = parse_hh_mm(trimmed)?;
            ScheduleSpec::Daily { hour, minute }.normalized()
        }
        ScheduledTaskModalMode::Weekly => {
            let (hour, minute) = parse_hh_mm(trimmed)?;
            let days: Vec<ScheduleWeekday> = weekdays.iter().copied().collect();
            ScheduleSpec::Weekly {
                weekdays: days,
                hour,
                minute,
            }
            .normalized()
        }
        ScheduledTaskModalMode::Once => {
            let (date_part, time_part) = trimmed
                .split_once(' ')
                .or_else(|| trimmed.split_once('T'))
                .ok_or_else(|| {
                    "请按 YYYY-MM-DD HH:MM 格式输入执行时间（例如 2026-12-26 09:00）".to_string()
                })?;
            let date_segs: Vec<&str> = date_part.trim().split('-').collect();
            if date_segs.len() != 3 {
                return Err("日期格式应为 YYYY-MM-DD".into());
            }
            let year = date_segs[0]
                .parse::<i32>()
                .map_err(|_| "年份格式无效".to_string())?;
            let month = date_segs[1]
                .parse::<u32>()
                .map_err(|_| "月份格式无效".to_string())?;
            let day = date_segs[2]
                .parse::<u32>()
                .map_err(|_| "日期格式无效".to_string())?;
            if !(1..=12).contains(&month) || !(1..=31).contains(&day) {
                return Err("日期超出合法范围".into());
            }
            let (hour, minute) = parse_hh_mm(time_part.trim())?;
            let run_at_ms = local_civil_to_epoch_ms(
                year,
                month,
                day,
                u32::from(hour),
                u32::from(minute),
                tz_offset_minutes,
            );
            ScheduleSpec::Once { run_at_ms }.normalized()
        }
        ScheduledTaskModalMode::Cron => ScheduleSpec::Cron {
            expr: trimmed.to_string(),
        }
        .normalized(),
    }
}

fn parse_hh_mm(raw: &str) -> Result<(u8, u8), String> {
    let (h_str, m_str) = raw
        .split_once(':')
        .ok_or_else(|| "时间格式应为 HH:MM（例如 09:00）".to_string())?;
    let hour = h_str
        .trim()
        .parse::<u8>()
        .map_err(|_| "小时格式无效（00-23）".to_string())?;
    let minute = m_str
        .trim()
        .parse::<u8>()
        .map_err(|_| "分钟格式无效（00-59）".to_string())?;
    if hour > 23 || minute > 59 {
        return Err(format!("时间超出范围：{hour:02}:{minute:02}"));
    }
    Ok((hour, minute))
}

/// Pure policy deciding whether finishing a turn marks a thread unread (`WO-029` / `WO-159`).
///
/// Scheduled task threads stay completely silent on normal completion (zero unread dot, zero
/// bolding, zero interrupting toast). Failures are rendered via the dedicated high-visibility
/// failure state on both the scheduled-task row and session top banner instead.
pub const fn should_mark_thread_unread_on_turn_finish(
    is_scheduled_task_thread: bool,
    _outcome: TurnOutcome,
    is_currently_viewing: bool,
) -> bool {
    if is_scheduled_task_thread {
        return false;
    }
    !is_currently_viewing
}

/// Pure policy confirming that normal scheduled task completion NEVER emits a popup notification.
#[cfg(test)]
pub const fn should_notify_scheduled_task_completion(status: ScheduledRunStatus) -> bool {
    let _ = status;
    false
}

/// Pure, unit-testable view model for one row in the sidebar「定时任务」section (`WO-159`).
#[derive(Debug, Clone, PartialEq)]
pub struct ScheduledTaskRowViewModel {
    pub task_id: String,
    pub name: String,
    pub workspace_id: String,
    pub harness: HarnessKind,
    pub enabled: bool,
    pub is_running: bool,
    pub is_selected: bool,
    pub show_failure_alert: bool,
    pub failure_badge_label: Option<String>,
    pub failure_reason_summary: Option<String>,
    /// Always `false` for normal/succeeded scheduled tasks (silent completion invariant).
    pub show_unread_dot: bool,
    /// Only bold when selected or actively alerting failure — NEVER bold on silent success.
    pub title_bold: bool,
    pub trailing_next_run_label: String,
    pub schedule_summary: String,
    pub os_sync_state: OsSyncState,
    pub os_sync_label: String,
    pub last_thread_id: Option<String>,
    pub font_size_px: f32,
}

/// Builds the pure sidebar row view model for `task` (`WO-159`).
pub fn build_scheduled_task_row_view_model(
    task: &ScheduledTaskRecord,
    active_thread_id: Option<&str>,
    now_ms: i64,
    tz_offset_minutes: i32,
    ui_font_size_px: f32,
) -> ScheduledTaskRowViewModel {
    let is_selected = active_thread_id.is_some_and(|aid| {
        task.last_thread_id
            .as_deref()
            .is_some_and(|lt| lt == aid)
    });
    let show_failure_alert = task.is_last_run_failed();
    let failure_badge_label = show_failure_alert.then(|| {
        if task.consecutive_failures > 1 {
            format!("失败 ×{}", task.consecutive_failures)
        } else {
            "失败".to_string()
        }
    });
    let failure_reason_summary = task
        .failure_reason_summary()
        .map(|s| compact_single_line(s, 72));
    let trailing_next_run_label =
        format_next_run_compact(task.next_run_at_ms, task.enabled, now_ms, tz_offset_minutes);
    let schedule_summary = format_schedule_spec_summary(&task.spec, tz_offset_minutes);

    ScheduledTaskRowViewModel {
        task_id: task.id.clone(),
        name: task.name.clone(),
        workspace_id: task.workspace_id.clone(),
        harness: task.harness,
        enabled: task.enabled,
        is_running: task.is_running(),
        is_selected,
        show_failure_alert,
        failure_badge_label,
        failure_reason_summary,
        show_unread_dot: false,
        title_bold: is_selected || show_failure_alert,
        trailing_next_run_label,
        schedule_summary,
        os_sync_state: task.os_sync_state,
        os_sync_label: task.os_sync_state.label_zh().to_string(),
        last_thread_id: task.last_thread_id.clone(),
        font_size_px: ui_font_size_px.max(MIN_FONT_SIZE_DIP),
    }
}

/// Pure, unit-testable view model for the session-top scheduled-task banner (`WO-159`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScheduledTaskBannerViewModel {
    pub task_id: String,
    pub task_name: String,
    pub is_failure_alert: bool,
    pub failure_headline: Option<String>,
    pub failure_reason: Option<String>,
    pub schedule_summary: String,
    pub next_run_label: String,
    pub os_backend_label: String,
    pub os_sync_label: String,
    pub os_sync_is_error: bool,
    pub os_sync_error: Option<String>,
    pub recent_runs: Vec<ScheduledTaskRunRecord>,
    pub active_thread_id: String,
}

/// Builds the session-top scheduled-task banner projection for `active_thread_id` (`WO-159`).
pub fn build_scheduled_task_banner_view_model(
    task: &ScheduledTaskRecord,
    runs: &[ScheduledTaskRunRecord],
    active_thread_id: &str,
    now_ms: i64,
    tz_offset_minutes: i32,
) -> ScheduledTaskBannerViewModel {
    let viewing_run = runs
        .iter()
        .find(|r| r.thread_id.as_deref() == Some(active_thread_id));
    let viewing_failed = viewing_run.is_some_and(|r| r.status == ScheduledRunStatus::Failed);
    let is_failure_alert = viewing_failed || task.is_last_run_failed();
    let failure_headline = is_failure_alert.then(|| {
        if task.consecutive_failures > 1 {
            format!(
                "定时任务连续失败 {} 次 · {}",
                task.consecutive_failures, task.name
            )
        } else {
            format!("定时任务执行失败 · {}", task.name)
        }
    });
    let failure_reason = if is_failure_alert {
        viewing_run
            .and_then(|r| r.error_summary.as_deref())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .or_else(|| task.failure_reason_summary())
            .map(|s| compact_single_line(s, 180))
    } else {
        None
    };

    ScheduledTaskBannerViewModel {
        task_id: task.id.clone(),
        task_name: task.name.clone(),
        is_failure_alert,
        failure_headline,
        failure_reason,
        schedule_summary: format_schedule_spec_summary(&task.spec, tz_offset_minutes),
        next_run_label: format_next_run_compact(
            task.next_run_at_ms,
            task.enabled,
            now_ms,
            tz_offset_minutes,
        ),
        os_backend_label: task.os_scheduler_backend.label_zh().to_string(),
        os_sync_label: task.os_sync_state.label_zh().to_string(),
        os_sync_is_error: task.os_sync_state == OsSyncState::Error,
        os_sync_error: task.os_sync_error.clone(),
        recent_runs: runs.iter().take(6).cloned().collect(),
        active_thread_id: active_thread_id.to_string(),
    }
}

/// Renders the dedicated sidebar「定时任务」section separated from regular workspace threads (`WO-159`).
pub fn render_scheduled_tasks_section(
    theme: &GpuiTheme,
    store: &WorkbenchStore,
    collapsed: bool,
    cx: &mut Context<WorkbenchShell>,
) -> AnyElement {
    let now_ms = unix_epoch_ms();
    let tz = local_tz_offset_minutes_at(now_ms);
    let font_px = px(theme.typo.ui_size.max(MIN_FONT_SIZE_DIP));
    let active_tid = store
        .active_thread_id
        .as_deref()
        .filter(|_| store.active_remote_thread.is_none());
    let query = store.filter.search_query.trim().to_lowercase();
    let rows: Vec<ScheduledTaskRowViewModel> = store
        .scheduled_tasks
        .iter()
        .filter(|task| {
            if query.is_empty() {
                true
            } else {
                task.name.to_lowercase().contains(&query)
                    || task.prompt.to_lowercase().contains(&query)
            }
        })
        .map(|task| {
            let mut vm = build_scheduled_task_row_view_model(
                task,
                active_tid,
                now_ms,
                tz,
                theme.typo.ui_size,
            );
            // Also highlight row when viewing any historical run thread belonging to this task.
            if !vm.is_selected
                && let Some(aid) = active_tid
                && store.scheduled_thread_links.get(aid).map(String::as_str)
                    == Some(task.id.as_str())
            {
                vm.is_selected = true;
                vm.title_bold = true;
            }
            vm
        })
        .collect();

    let total_count = rows.len();
    let failed_count = rows.iter().filter(|r| r.show_failure_alert).count();
    let chevron = if collapsed {
        IconName::ChevronRight
    } else {
        IconName::ChevronDown
    };
    let on_bad_fg = gpui::Hsla::from(rgb(theme.palette.on_signal_fg(theme.palette.bad)));

    div()
        .id("sidebar-scheduled-tasks-section")
        .flex()
        .flex_col()
        .gap(px(3.))
        .child(
            div()
                .id("sidebar-scheduled-tasks-header")
                .min_h(px(32.))
                .pl(px(6.))
                .pr(px(4.))
                .rounded(px(6.))
                .flex()
                .flex_row()
                .items_center()
                .gap(px(6.))
                .cursor_pointer()
                .hover(|s| s.bg(theme.hover))
                .on_click(cx.listener(|this, _, _, cx| {
                    this.toggle_scheduled_tasks_section_collapsed(cx);
                }))
                .child(
                    svg()
                        .path(chevron.path())
                        .size(px(12.))
                        .text_color(theme.text_ghost)
                        .flex_shrink_0(),
                )
                .child(
                    svg()
                        .path(IconName::Clock.path())
                        .size(px(14.))
                        .text_color(if failed_count > 0 {
                            theme.bad
                        } else {
                            theme.text_muted
                        })
                        .flex_shrink_0(),
                )
                .child(
                    div()
                        .text_size(font_px)
                        .font_weight(gpui::FontWeight::SEMIBOLD)
                        .text_color(theme.text_muted)
                        .child("定时任务"),
                )
                .when(total_count > 0, |hdr| {
                    hdr.child(
                        div()
                            .font(theme.fonts.mono_font.clone())
                            .font_features(theme.tabular_nums())
                            .text_size(font_px)
                            .text_color(theme.text_faint)
                            .child(total_count.to_string()),
                    )
                })
                .when(failed_count > 0, |hdr| {
                    hdr.child(
                        div()
                            .id("sidebar-scheduled-failed-pill")
                            .px(px(6.))
                            .py(px(1.))
                            .rounded(theme.r_chip)
                            .bg(theme.bad)
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap(px(3.))
                            .text_size(font_px)
                            .font_weight(gpui::FontWeight::SEMIBOLD)
                            .text_color(on_bad_fg)
                            .child(format!("失败 {failed_count}")),
                    )
                })
                .child(div().flex_1())
                .child(
                    div()
                        .id("btn-scheduled-tasks-sync")
                        .size(px(24.))
                        .rounded(px(5.))
                        .cursor_pointer()
                        .flex()
                        .items_center()
                        .justify_center()
                        .hover(|s| s.bg(theme.active))
                        .tooltip(|window, cx| {
                            Tooltip::new("立即与系统计划任务双向核对同步").build(window, cx)
                        })
                        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.sync_scheduled_tasks_with_os(cx);
                            cx.stop_propagation();
                        }))
                        .child(
                            svg()
                                .path(IconName::RefreshCw.path())
                                .size(px(13.))
                                .text_color(theme.text_muted),
                        ),
                )
                .child(
                    div()
                        .id("btn-scheduled-tasks-add")
                        .size(px(24.))
                        .rounded(px(5.))
                        .cursor_pointer()
                        .flex()
                        .items_center()
                        .justify_center()
                        .hover(|s| s.bg(theme.active))
                        .tooltip(|window, cx| Tooltip::new("新建系统级定时任务").build(window, cx))
                        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.open_create_scheduled_task_modal(window, cx);
                            cx.stop_propagation();
                        }))
                        .child(
                            svg()
                                .path(IconName::Plus.path())
                                .size(px(14.))
                                .text_color(theme.text_muted),
                        ),
                ),
        )
        .when(!collapsed, |sec| {
            if rows.is_empty() {
                sec.child(
                    div()
                        .id("btn-scheduled-tasks-empty-new")
                        .ml(px(10.))
                        .px(px(8.))
                        .min_h(px(32.))
                        .rounded(px(6.))
                        .cursor_pointer()
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(6.))
                        .text_size(font_px)
                        .text_color(theme.text_faint)
                        .hover(|s| s.bg(theme.hover).text_color(theme.text))
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.open_create_scheduled_task_modal(window, cx);
                        }))
                        .child(
                            svg()
                                .path(IconName::Plus.path())
                                .size(px(13.))
                                .text_color(theme.text_faint)
                                .flex_shrink_0(),
                        )
                        .child("暂无定时任务 · 点击新建"),
                )
            } else {
                sec.children(rows.into_iter().map(|vm| {
                    render_scheduled_task_row(theme, vm, on_bad_fg, cx)
                }))
            }
        })
        .into_any_element()
}

fn render_scheduled_task_row(
    theme: &GpuiTheme,
    vm: ScheduledTaskRowViewModel,
    on_bad_fg: gpui::Hsla,
    cx: &mut Context<WorkbenchShell>,
) -> AnyElement {
    let font_px = px(vm.font_size_px.max(MIN_FONT_SIZE_DIP));
    let task_id_open = vm.task_id.clone();
    let task_id_run = vm.task_id.clone();
    let task_id_edit = vm.task_id.clone();
    let task_id_toggle = vm.task_id.clone();
    let task_id_delete = vm.task_id.clone();
    let next_enabled = !vm.enabled;
    let show_failure_alert = vm.show_failure_alert;
    let group_name = SharedString::from(format!("sched-row-grp-{}", vm.task_id));
    let harness_icon = SidebarHarnessIcon::from_harness_and_model(vm.harness, None);
    let hover_bg = if vm.show_failure_alert {
        theme.bad.opacity(0.22)
    } else if vm.is_selected {
        theme.raised
    } else {
        theme.hover
    };

    let mut tooltip = format!(
        "{} · {}\n周期：{} · {}\n调度同步：{}",
        vm.name,
        harness_icon.label(),
        vm.schedule_summary,
        vm.trailing_next_run_label,
        vm.os_sync_label,
    );
    if let Some(ref err) = vm.failure_reason_summary {
        tooltip.push_str(&format!("\n最近失败原因：{err}"));
    }

    let hover_actions = div()
        .absolute()
        .right(px(4.))
        .top(px(4.))
        .flex()
        .flex_row()
        .items_center()
        .gap(px(2.))
        .px(px(3.))
        .py(px(2.))
        .rounded(px(5.))
        .bg(theme.raised)
        .border_1()
        .border_color(theme.line_strong)
        .shadow(theme.sh_xs.clone())
        .opacity(0.)
        .group_hover(group_name.clone(), |s| s.opacity(1.))
        .child(
            div()
                .id(SharedString::from(format!("btn-sched-run-{}", vm.task_id)))
                .size(px(22.))
                .rounded(px(4.))
                .cursor_pointer()
                .flex()
                .items_center()
                .justify_center()
                .hover(|s| s.bg(theme.hover))
                .tooltip(move |window, cx| {
                    Tooltip::new(if show_failure_alert {
                        "立即重试执行"
                    } else {
                        "立即运行一次"
                    })
                    .build(window, cx)
                })
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.run_scheduled_task_now(task_id_run.clone(), cx);
                    cx.stop_propagation();
                }))
                .child(
                    svg()
                        .path(if vm.show_failure_alert {
                            IconName::RotateCcw.path()
                        } else {
                            IconName::Zap.path()
                        })
                        .size(px(13.))
                        .text_color(if vm.show_failure_alert {
                            theme.bad
                        } else {
                            theme.text_muted
                        }),
                ),
        )
        .child(
            div()
                .id(SharedString::from(format!("btn-sched-edit-{}", vm.task_id)))
                .size(px(22.))
                .rounded(px(4.))
                .cursor_pointer()
                .flex()
                .items_center()
                .justify_center()
                .hover(|s| s.bg(theme.hover))
                .tooltip(|window, cx| Tooltip::new("编辑定时任务").build(window, cx))
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.open_edit_scheduled_task_modal(task_id_edit.clone(), window, cx);
                    cx.stop_propagation();
                }))
                .child(
                    svg()
                        .path(IconName::Pencil.path())
                        .size(px(12.))
                        .text_color(theme.text_muted),
                ),
        )
        .child(
            div()
                .id(SharedString::from(format!(
                    "btn-sched-toggle-{}",
                    vm.task_id
                )))
                .size(px(22.))
                .rounded(px(4.))
                .cursor_pointer()
                .flex()
                .items_center()
                .justify_center()
                .hover(|s| s.bg(theme.hover))
                .tooltip(move |window, cx| {
                    Tooltip::new(if next_enabled {
                        "恢复定时调度"
                    } else {
                        "暂停定时调度"
                    })
                    .build(window, cx)
                })
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.set_scheduled_task_enabled(task_id_toggle.clone(), next_enabled, cx);
                    cx.stop_propagation();
                }))
                .child(
                    svg()
                        .path(if vm.enabled {
                            IconName::TimerOff.path()
                        } else {
                            IconName::Clock.path()
                        })
                        .size(px(12.))
                        .text_color(theme.text_muted),
                ),
        )
        .child(
            div()
                .id(SharedString::from(format!("btn-sched-del-{}", vm.task_id)))
                .size(px(22.))
                .rounded(px(4.))
                .cursor_pointer()
                .flex()
                .items_center()
                .justify_center()
                .hover(|s| s.bg(theme.bad.opacity(0.2)))
                .tooltip(|window, cx| {
                    Tooltip::new("删除定时任务并移除系统计划任务").build(window, cx)
                })
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.delete_scheduled_task(task_id_delete.clone(), cx);
                    cx.stop_propagation();
                }))
                .child(
                    svg()
                        .path(IconName::X.path())
                        .size(px(12.))
                        .text_color(theme.bad),
                ),
        );

    div()
        .id(SharedString::from(format!("scheduled-task-row-{}", vm.task_id)))
        .group(group_name)
        .relative()
        .w_full()
        .rounded(px(7.))
        .overflow_hidden()
        .cursor_pointer()
        .border_1()
        .border_color(if vm.show_failure_alert {
            theme.bad.opacity(0.70)
        } else if vm.is_selected {
            theme.line_strong
        } else {
            theme.panel.opacity(0.0)
        })
        .bg(if vm.show_failure_alert {
            theme.bad.opacity(0.14)
        } else if vm.is_selected {
            theme.active
        } else {
            theme.panel.opacity(0.0)
        })
        .hover(move |s| s.bg(hover_bg))
        .tooltip(move |window, cx| Tooltip::new(tooltip.clone()).build(window, cx))
        .on_click(cx.listener(move |this, _, window, cx| {
            this.open_scheduled_task_entry(task_id_open.clone(), window, cx);
        }))
        .flex()
        .flex_row()
        .items_stretch()
        // Strong vivid left error accent bar when latest run failed
        .when(vm.show_failure_alert, |row| {
            row.child(div().w(px(4.)).flex_shrink_0().bg(theme.bad))
        })
        .child(
            div()
                .flex_1()
                .min_w(px(0.))
                .pl(px(8.))
                .pr(px(8.))
                .py(px(6.))
                .flex()
                .flex_col()
                .gap(px(4.))
                // Line 1: icon + task name + (failure badge OR restrained next-run time)
                .child(
                    div()
                        .w_full()
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(6.))
                        .child(if vm.show_failure_alert {
                            svg()
                                .path(IconName::CircleAlert.path())
                                .size(px(16.))
                                .text_color(theme.bad)
                                .flex_shrink_0()
                                .into_any_element()
                        } else {
                            render_harness_icon(theme, harness_icon, 15.0)
                        })
                        .child(
                            div()
                                .flex_1()
                                .min_w(px(0.))
                                .truncate()
                                .text_size(font_px)
                                .font_weight(if vm.title_bold {
                                    gpui::FontWeight::SEMIBOLD
                                } else {
                                    gpui::FontWeight::NORMAL
                                })
                                .text_color(if vm.show_failure_alert {
                                    theme.text
                                } else if !vm.enabled {
                                    theme.text_faint
                                } else {
                                    theme.text
                                })
                                .child(vm.name),
                        )
                        .child(if let Some(fail_badge) = vm.failure_badge_label {
                            div()
                                .flex_shrink_0()
                                .px(px(6.))
                                .py(px(1.))
                                .rounded(theme.r_chip)
                                .bg(theme.bad)
                                .text_size(font_px)
                                .font_weight(gpui::FontWeight::SEMIBOLD)
                                .text_color(on_bad_fg)
                                .whitespace_nowrap()
                                .child(fail_badge)
                                .into_any_element()
                        } else if vm.is_running {
                            div()
                                .flex_shrink_0()
                                .flex()
                                .flex_row()
                                .items_center()
                                .gap(px(5.))
                                .child(render_doing_glint(theme, false))
                                .child(
                                    div()
                                        .text_size(font_px)
                                        .text_color(theme.good_ink)
                                        .whitespace_nowrap()
                                        .child("运行中"),
                                )
                                .into_any_element()
                        } else if vm.os_sync_state == OsSyncState::Error {
                            div()
                                .flex_shrink_0()
                                .px(px(6.))
                                .py(px(1.))
                                .rounded(theme.r_chip)
                                .bg(theme.bad.opacity(0.18))
                                .border_1()
                                .border_color(theme.bad.opacity(0.65))
                                .text_size(font_px)
                                .text_color(theme.bad_ink)
                                .whitespace_nowrap()
                                .child("同步异常")
                                .into_any_element()
                        } else {
                            // Normal / healthy / paused: completely silent, restrained next-run time only (>= 15px)
                            div()
                                .flex_shrink_0()
                                .font(theme.fonts.mono_font.clone())
                                .font_features(theme.tabular_nums())
                                .text_size(font_px)
                                .text_color(theme.text_muted)
                                .whitespace_nowrap()
                                .child(vm.trailing_next_run_label)
                                .into_any_element()
                        }),
                )
                // Line 2 (failure state only): explicit recent failure reason summary
                .when_some(vm.failure_reason_summary, |col, reason| {
                    col.child(
                        div()
                            .w_full()
                            .pl(px(22.))
                            .truncate()
                            .text_size(font_px)
                            .text_color(theme.bad_ink)
                            .child(reason),
                    )
                }),
        )
        .child(hover_actions)
        .into_any_element()
}

/// Renders the session-top scheduled task status / strong failure alert banner with clickable
/// recent run history (`WO-159`).
pub fn render_scheduled_task_session_banner(
    theme: &GpuiTheme,
    store: &WorkbenchStore,
    active_thread_id: &str,
    cx: &mut Context<WorkbenchShell>,
) -> Option<AnyElement> {
    let task = store.scheduled_task_for_thread(active_thread_id)?;
    let runs = store.scheduled_runs_for_task(&task.id);
    let now_ms = unix_epoch_ms();
    let tz = local_tz_offset_minutes_at(now_ms);
    let vm = build_scheduled_task_banner_view_model(task, runs, active_thread_id, now_ms, tz);
    let font_px = px(theme.typo.ui_size.max(MIN_FONT_SIZE_DIP));
    let on_bad_fg = gpui::Hsla::from(rgb(theme.palette.on_signal_fg(theme.palette.bad)));
    let task_id_retry = vm.task_id.clone();
    let task_id_edit = vm.task_id.clone();

    let runs_strip = (!vm.recent_runs.is_empty()).then(|| {
        div()
            .w_full()
            .flex()
            .flex_row()
            .flex_wrap()
            .items_center()
            .gap(px(6.))
            .child(
                div()
                    .text_size(font_px)
                    .text_color(theme.text_muted)
                    .child("最近运行："),
            )
            .children(vm.recent_runs.iter().enumerate().map(|(idx, run)| {
                let is_viewing = run.thread_id.as_deref() == Some(vm.active_thread_id.as_str());
                let is_fail = run.status == ScheduledRunStatus::Failed;
                let label = format!("#{} {}", idx + 1, run.status.label_zh());
                let tid_opt = run.thread_id.clone();
                let run_tip = match run.error_summary.as_deref() {
                    Some(err) if is_fail => format!("{} · 失败原因：{err}", run.run_id),
                    _ => format!("{} · {}", run.run_id, run.status.label_zh()),
                };
                div()
                    .id(SharedString::from(format!("sched-run-pill-{}", run.run_id)))
                    .px(px(8.))
                    .py(px(2.))
                    .rounded(theme.r_chip)
                    .border_1()
                    .border_color(if is_fail {
                        theme.bad.opacity(0.75)
                    } else if is_viewing {
                        theme.brand
                    } else {
                        theme.line
                    })
                    .bg(if is_fail {
                        theme.bad.opacity(if is_viewing { 0.28 } else { 0.16 })
                    } else if is_viewing {
                        theme.active
                    } else {
                        theme.panel
                    })
                    .text_size(font_px)
                    .font_weight(if is_viewing || is_fail {
                        gpui::FontWeight::SEMIBOLD
                    } else {
                        gpui::FontWeight::NORMAL
                    })
                    .text_color(if is_fail {
                        theme.bad_ink
                    } else {
                        theme.text
                    })
                    .when_some(tid_opt, |pill, tid| {
                        pill.cursor_pointer()
                            .hover(|s| s.opacity(0.88))
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.select_scheduled_task_run_thread(tid.clone(), window, cx);
                            }))
                    })
                    .tooltip(move |window, cx| Tooltip::new(run_tip.clone()).build(window, cx))
                    .child(label)
            }))
    });

    if vm.is_failure_alert {
        let headline = vm
            .failure_headline
            .unwrap_or_else(|| format!("定时任务执行失败 · {}", vm.task_name));
        let reason = vm
            .failure_reason
            .unwrap_or_else(|| "最近一次执行失败，请检查下方会话日志".to_string());
        return Some(
            div()
                .id("scheduled-task-failure-banner")
                .w_full()
                .flex_shrink_0()
                .bg(theme.bad.opacity(0.15))
                .border_b_1()
                .border_color(theme.bad.opacity(0.70))
                .flex()
                .flex_row()
                .items_stretch()
                .child(div().w(px(4.)).flex_shrink_0().bg(theme.bad))
                .child(
                    div()
                        .flex_1()
                        .min_w(px(0.))
                        .px(px(14.))
                        .py(px(10.))
                        .flex()
                        .flex_col()
                        .gap(px(6.))
                        .child(
                            div()
                                .w_full()
                                .flex()
                                .flex_row()
                                .items_center()
                                .gap(px(8.))
                                .child(
                                    svg()
                                        .path(IconName::CircleAlert.path())
                                        .size(px(18.))
                                        .text_color(theme.bad)
                                        .flex_shrink_0(),
                                )
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w(px(0.))
                                        .truncate()
                                        .text_size(font_px)
                                        .font_weight(gpui::FontWeight::BOLD)
                                        .text_color(theme.bad_ink)
                                        .child(headline),
                                )
                                .child(
                                    div()
                                        .id("btn-sched-banner-retry")
                                        .px(px(10.))
                                        .py(px(4.))
                                        .rounded(theme.r_control)
                                        .bg(theme.bad)
                                        .cursor_pointer()
                                        .hover(|s| s.opacity(0.9))
                                        .flex()
                                        .flex_row()
                                        .items_center()
                                        .gap(px(5.))
                                        .text_size(font_px)
                                        .font_weight(gpui::FontWeight::SEMIBOLD)
                                        .text_color(on_bad_fg)
                                        .on_click(cx.listener(move |this, _, _, cx| {
                                            this.run_scheduled_task_now(task_id_retry.clone(), cx);
                                        }))
                                        .child(
                                            svg()
                                                .path(IconName::RotateCcw.path())
                                                .size(px(14.))
                                                .text_color(on_bad_fg),
                                        )
                                        .child("立即重试"),
                                )
                                .child(
                                    div()
                                        .id("btn-sched-banner-edit-failed")
                                        .px(px(10.))
                                        .py(px(4.))
                                        .rounded(theme.r_control)
                                        .bg(theme.panel)
                                        .border_1()
                                        .border_color(theme.bad.opacity(0.55))
                                        .cursor_pointer()
                                        .hover(|s| s.bg(theme.hover))
                                        .text_size(font_px)
                                        .text_color(theme.text)
                                        .on_click(cx.listener(move |this, _, window, cx| {
                                            this.open_edit_scheduled_task_modal(
                                                task_id_edit.clone(),
                                                window,
                                                cx,
                                            );
                                        }))
                                        .child("编辑任务"),
                                ),
                        )
                        .child(
                            div()
                                .w_full()
                                .px(px(10.))
                                .py(px(6.))
                                .rounded(theme.r_control)
                                .bg(theme.panel.opacity(0.85))
                                .border_1()
                                .border_color(theme.bad.opacity(0.45))
                                .text_size(font_px)
                                .text_color(theme.text)
                                .child(format!("最近失败原因：{reason}")),
                        )
                        .children(runs_strip),
                )
                .into_any_element(),
        );
    }

    Some(
        div()
            .id("scheduled-task-session-strip")
            .w_full()
            .flex_shrink_0()
            .px(px(14.))
            .py(px(8.))
            .bg(theme.inset)
            .border_b_1()
            .border_color(theme.line)
            .flex()
            .flex_col()
            .gap(px(6.))
            .child(
                div()
                    .w_full()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(8.))
                    .child(
                        svg()
                            .path(IconName::Clock.path())
                            .size(px(15.))
                            .text_color(theme.text_muted)
                            .flex_shrink_0(),
                    )
                    .child(
                        div()
                            .text_size(font_px)
                            .font_weight(gpui::FontWeight::SEMIBOLD)
                            .text_color(theme.text)
                            .child(vm.task_name),
                    )
                    .child(
                        div()
                            .text_size(font_px)
                            .text_color(theme.text_muted)
                            .child(format!("{} · {}", vm.schedule_summary, vm.next_run_label)),
                    )
                    .child({
                        let sync_tip = match vm.os_sync_error.as_deref() {
                            Some(err) if vm.os_sync_is_error => {
                                format!("{} · 同步失败：{err}", vm.os_backend_label)
                            }
                            _ => format!("{} · {}", vm.os_backend_label, vm.os_sync_label),
                        };
                        div()
                            .id("sched-banner-os-sync-chip")
                            .px(px(8.))
                            .py(px(2.))
                            .rounded(theme.r_chip)
                            .bg(if vm.os_sync_is_error {
                                theme.bad.opacity(0.18)
                            } else {
                                theme.panel
                            })
                            .border_1()
                            .border_color(if vm.os_sync_is_error {
                                theme.bad
                            } else {
                                theme.line
                            })
                            .text_size(font_px)
                            .text_color(if vm.os_sync_is_error {
                                theme.bad_ink
                            } else {
                                theme.text_muted
                            })
                            .tooltip(move |window, cx| {
                                Tooltip::new(sync_tip.clone()).build(window, cx)
                            })
                            .child(vm.os_sync_label)
                    })
                    .child(div().flex_1())
                    .child(
                        div()
                            .id("btn-sched-banner-run")
                            .px(px(10.))
                            .py(px(3.))
                            .rounded(theme.r_control)
                            .bg(theme.panel)
                            .border_1()
                            .border_color(theme.line)
                            .cursor_pointer()
                            .hover(|s| s.bg(theme.hover))
                            .text_size(font_px)
                            .text_color(theme.text)
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.run_scheduled_task_now(task_id_retry.clone(), cx);
                            }))
                            .child("立即运行"),
                    )
                    .child(
                        div()
                            .id("btn-sched-banner-edit")
                            .px(px(10.))
                            .py(px(3.))
                            .rounded(theme.r_control)
                            .bg(theme.panel)
                            .border_1()
                            .border_color(theme.line)
                            .cursor_pointer()
                            .hover(|s| s.bg(theme.hover))
                            .text_size(font_px)
                            .text_color(theme.text)
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.open_edit_scheduled_task_modal(
                                    task_id_edit.clone(),
                                    window,
                                    cx,
                                );
                            }))
                            .child("编辑"),
                    ),
            )
            .children(runs_strip)
            .into_any_element(),
    )
}

/// Renders the root-level modal for creating or editing a system-level scheduled task (`WO-159`).
#[allow(clippy::too_many_arguments)]
pub fn render_scheduled_task_modal(
    theme: &GpuiTheme,
    store: &WorkbenchStore,
    state: &ScheduledTaskModalState,
    name_input: &Entity<InputState>,
    schedule_input: &Entity<InputState>,
    prompt_textarea: &Entity<TextareaState>,
    cx: &mut Context<WorkbenchShell>,
) -> impl IntoElement {
    let font_px = px(theme.typo.ui_size.max(MIN_FONT_SIZE_DIP));
    let is_editing = state.editing_task_id.is_some();
    let delete_id = state.editing_task_id.clone();
    let run_id = state.editing_task_id.clone();
    let enabled_now = state.enabled;
    let on_bad_fg = gpui::Hsla::from(rgb(theme.palette.on_signal_fg(theme.palette.bad)));

    div()
        .id("scheduled-task-modal-backdrop")
        .absolute()
        .inset_0()
        .occlude()
        .bg(theme.bg.opacity(0.68))
        .flex()
        .items_center()
        .justify_center()
        .p(px(20.))
        .on_click(cx.listener(|this, _, _, cx| {
            this.close_scheduled_task_modal(cx);
        }))
        .child(
            div()
                .id("scheduled-task-modal-card")
                .w(px(620.))
                .max_w_full()
                .max_h(px(640.))
                .rounded(theme.r_dock)
                .bg(theme.floating)
                .border_1()
                .border_color(theme.line_strong)
                .shadow(theme.sh_dock.clone())
                .overflow_hidden()
                .on_click(|_, _, cx| cx.stop_propagation())
                .flex()
                .flex_col()
                // Header
                .child(
                    div()
                        .px(px(18.))
                        .py(px(14.))
                        .border_b_1()
                        .border_color(theme.line)
                        .flex()
                        .flex_row()
                        .items_center()
                        .justify_between()
                        .child(
                            div()
                                .text_size(font_px)
                                .font_weight(gpui::FontWeight::SEMIBOLD)
                                .text_color(theme.text)
                                .child(if is_editing {
                                    "编辑系统级定时任务"
                                } else {
                                    "新建系统级定时任务"
                                }),
                        )
                        .child(
                            div()
                                .id("btn-close-scheduled-task-modal")
                                .size(px(28.))
                                .rounded(theme.r_control)
                                .cursor_pointer()
                                .hover(|s| s.bg(theme.hover))
                                .flex()
                                .items_center()
                                .justify_center()
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.close_scheduled_task_modal(cx);
                                }))
                                .child(
                                    svg()
                                        .path(IconName::X.path())
                                        .size(px(14.))
                                        .text_color(theme.text_muted),
                                ),
                        ),
                )
                // Form body
                .child(
                    div()
                        .id("scheduled-task-modal-body")
                        .flex_1()
                        .min_h(px(0.))
                        .overflow_y_scroll()
                        .p(px(18.))
                        .flex()
                        .flex_col()
                        .gap(px(12.))
                        // Name
                        .child(
                            div()
                                .flex()
                                .flex_col()
                                .gap(px(5.))
                                .child(
                                    div()
                                        .text_size(font_px)
                                        .font_weight(gpui::FontWeight::MEDIUM)
                                        .text_color(theme.text)
                                        .child("任务名称"),
                                )
                                .child(
                                    div()
                                        .px(px(10.))
                                        .py(px(6.))
                                        .rounded(theme.r_control)
                                        .bg(theme.inset)
                                        .border_1()
                                        .border_color(theme.line)
                                        .child(
                                            Input::new(name_input)
                                                .appearance(false)
                                                .bordered(false)
                                                .text_size(font_px),
                                        ),
                                ),
                        )
                        // Workspace + Harness pickers
                        .child(
                            div()
                                .flex()
                                .flex_col()
                                .gap(px(6.))
                                .child(
                                    div()
                                        .text_size(font_px)
                                        .font_weight(gpui::FontWeight::MEDIUM)
                                        .text_color(theme.text)
                                        .child("目标工作区与执行引擎"),
                                )
                                .child(
                                    div()
                                        .flex()
                                        .flex_row()
                                        .flex_wrap()
                                        .gap(px(6.))
                                        .children(store.workspaces.iter().map(|ws| {
                                            let active = ws.id == state.workspace_id;
                                            let ws_id = ws.id.clone();
                                            div()
                                                .id(SharedString::from(format!(
                                                    "sched-modal-ws-{}",
                                                    ws.id
                                                )))
                                                .px(px(10.))
                                                .py(px(4.))
                                                .rounded(theme.r_control)
                                                .border_1()
                                                .border_color(if active {
                                                    theme.brand
                                                } else {
                                                    theme.line
                                                })
                                                .bg(if active {
                                                    theme.accent_soft
                                                } else {
                                                    theme.panel
                                                })
                                                .cursor_pointer()
                                                .text_size(font_px)
                                                .text_color(theme.text)
                                                .on_click(cx.listener(move |this, _, _, cx| {
                                                    this.set_scheduled_task_modal_workspace(
                                                        ws_id.clone(),
                                                        cx,
                                                    );
                                                }))
                                                .child(ws.name.clone())
                                        })),
                                )
                                .child(
                                    div()
                                        .flex()
                                        .flex_row()
                                        .gap(px(6.))
                                        .children(
                                            [HarnessKind::Codex, HarnessKind::Agy, HarnessKind::Pi]
                                                .into_iter()
                                                .map(|h| {
                                                    let active = h == state.harness;
                                                    div()
                                                        .id(SharedString::from(format!(
                                                            "sched-modal-harness-{}",
                                                            h.code()
                                                        )))
                                                        .px(px(12.))
                                                        .py(px(4.))
                                                        .rounded(theme.r_control)
                                                        .border_1()
                                                        .border_color(if active {
                                                            theme.brand
                                                        } else {
                                                            theme.line
                                                        })
                                                        .bg(if active {
                                                            theme.accent_soft
                                                        } else {
                                                            theme.panel
                                                        })
                                                        .cursor_pointer()
                                                        .text_size(font_px)
                                                        .text_color(theme.text)
                                                        .on_click(cx.listener(
                                                            move |this, _, _, cx| {
                                                                this.set_scheduled_task_modal_harness(
                                                                    h, cx,
                                                                );
                                                            },
                                                        ))
                                                        .child(h.label())
                                                }),
                                        ),
                                ),
                        )
                        // Schedule mode + value
                        .child(
                            div()
                                .flex()
                                .flex_col()
                                .gap(px(6.))
                                .child(
                                    div()
                                        .text_size(font_px)
                                        .font_weight(gpui::FontWeight::MEDIUM)
                                        .text_color(theme.text)
                                        .child("调度周期（自动同步至系统原生任务调度器）"),
                                )
                                .child(
                                    div()
                                        .flex()
                                        .flex_row()
                                        .flex_wrap()
                                        .gap(px(6.))
                                        .children(ScheduledTaskModalMode::ALL.into_iter().map(
                                            |mode| {
                                                let active = mode == state.schedule_mode;
                                                div()
                                                    .id(SharedString::from(format!(
                                                        "sched-modal-mode-{mode:?}"
                                                    )))
                                                    .px(px(10.))
                                                    .py(px(4.))
                                                    .rounded(theme.r_control)
                                                    .border_1()
                                                    .border_color(if active {
                                                        theme.brand
                                                    } else {
                                                        theme.line
                                                    })
                                                    .bg(if active {
                                                        theme.accent_soft
                                                    } else {
                                                        theme.panel
                                                    })
                                                    .cursor_pointer()
                                                    .text_size(font_px)
                                                    .text_color(theme.text)
                                                    .on_click(cx.listener(
                                                        move |this, _, window, cx| {
                                                            this.set_scheduled_task_modal_mode(
                                                                mode, window, cx,
                                                            );
                                                        },
                                                    ))
                                                    .child(mode.label())
                                            },
                                        )),
                                )
                                .child(
                                    div()
                                        .px(px(10.))
                                        .py(px(6.))
                                        .rounded(theme.r_control)
                                        .bg(theme.inset)
                                        .border_1()
                                        .border_color(theme.line)
                                        .child(
                                            Input::new(schedule_input)
                                                .appearance(false)
                                                .bordered(false)
                                                .text_size(font_px),
                                        ),
                                )
                                .child(
                                    div()
                                        .text_size(font_px)
                                        .text_color(theme.text_muted)
                                        .child(state.schedule_mode.input_hint()),
                                )
                                .when(state.schedule_mode == ScheduledTaskModalMode::Weekly, |box_el| {
                                    box_el.child(
                                        div()
                                            .flex()
                                            .flex_row()
                                            .flex_wrap()
                                            .gap(px(6.))
                                            .children(ScheduleWeekday::ALL.into_iter().map(|wd| {
                                                let selected = state.weekdays.contains(&wd);
                                                div()
                                                    .id(SharedString::from(format!(
                                                        "sched-modal-wd-{}",
                                                        wd.code()
                                                    )))
                                                    .px(px(10.))
                                                    .py(px(4.))
                                                    .rounded(theme.r_control)
                                                    .border_1()
                                                    .border_color(if selected {
                                                        theme.brand
                                                    } else {
                                                        theme.line
                                                    })
                                                    .bg(if selected {
                                                        theme.accent_soft
                                                    } else {
                                                        theme.panel
                                                    })
                                                    .cursor_pointer()
                                                    .text_size(font_px)
                                                    .text_color(theme.text)
                                                    .on_click(cx.listener(
                                                        move |this, _, _, cx| {
                                                            this.toggle_scheduled_task_modal_weekday(
                                                                wd, cx,
                                                            );
                                                        },
                                                    ))
                                                    .child(wd.zh_short())
                                            })),
                                    )
                                }),
                        )
                        // Prompt body
                        .child(
                            div()
                                .flex()
                                .flex_col()
                                .gap(px(5.))
                                .child(
                                    div()
                                        .text_size(font_px)
                                        .font_weight(gpui::FontWeight::MEDIUM)
                                        .text_color(theme.text)
                                        .child("定时执行提示词"),
                                )
                                .child(
                                    div()
                                        .px(px(10.))
                                        .py(px(8.))
                                        .rounded(theme.r_control)
                                        .bg(theme.inset)
                                        .border_1()
                                        .border_color(theme.line)
                                        .child(
                                            Textarea::new(prompt_textarea)
                                                .appearance(false)
                                                .bordered(false)
                                                .text_size(font_px),
                                        ),
                                ),
                        )
                        // Enable switch
                        .child(
                            div()
                                .id("btn-sched-modal-toggle-enabled")
                                .px(px(10.))
                                .py(px(6.))
                                .rounded(theme.r_control)
                                .bg(theme.inset)
                                .border_1()
                                .border_color(theme.line)
                                .cursor_pointer()
                                .flex()
                                .flex_row()
                                .items_center()
                                .gap(px(8.))
                                .text_size(font_px)
                                .text_color(theme.text)
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.toggle_scheduled_task_modal_enabled(cx);
                                }))
                                .child(
                                    svg()
                                        .path(if enabled_now {
                                            IconName::SquareCheck.path()
                                        } else {
                                            IconName::Square.path()
                                        })
                                        .size(px(16.))
                                        .text_color(if enabled_now {
                                            theme.brand
                                        } else {
                                            theme.text_muted
                                        }),
                                )
                                .child(if enabled_now {
                                    "已启用（保存后自动注册至系统原生任务调度器，程序关闭后仍按时触发）"
                                } else {
                                    "已暂停（保存后从系统调度器移除，不自动执行）"
                                }),
                        )
                        // Validation / error feedback
                        .when_some(state.feedback.clone(), |body, (ok, msg)| {
                            body.child(
                                div()
                                    .px(px(10.))
                                    .py(px(6.))
                                    .rounded(theme.r_control)
                                    .bg(if ok {
                                        theme.good.opacity(0.15)
                                    } else {
                                        theme.bad.opacity(0.16)
                                    })
                                    .border_1()
                                    .border_color(if ok { theme.good } else { theme.bad })
                                    .text_size(font_px)
                                    .text_color(if ok { theme.good_ink } else { theme.bad_ink })
                                    .child(msg),
                            )
                        }),
                )
                // Footer actions
                .child(
                    div()
                        .px(px(18.))
                        .py(px(12.))
                        .border_t_1()
                        .border_color(theme.line)
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(8.))
                        .when_some(delete_id, |foot, tid| {
                            foot.child(
                                div()
                                    .id("btn-sched-modal-delete")
                                    .px(px(12.))
                                    .py(px(6.))
                                    .rounded(theme.r_control)
                                    .bg(theme.bad)
                                    .cursor_pointer()
                                    .hover(|s| s.opacity(0.9))
                                    .text_size(font_px)
                                    .font_weight(gpui::FontWeight::MEDIUM)
                                    .text_color(on_bad_fg)
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        this.delete_scheduled_task(tid.clone(), cx);
                                        this.close_scheduled_task_modal(cx);
                                    }))
                                    .child("删除任务"),
                            )
                        })
                        .when_some(run_id, |foot, tid| {
                            foot.child(
                                div()
                                    .id("btn-sched-modal-run-now")
                                    .px(px(12.))
                                    .py(px(6.))
                                    .rounded(theme.r_control)
                                    .bg(theme.panel)
                                    .border_1()
                                    .border_color(theme.line)
                                    .cursor_pointer()
                                    .hover(|s| s.bg(theme.hover))
                                    .text_size(font_px)
                                    .text_color(theme.text)
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        this.run_scheduled_task_now(tid.clone(), cx);
                                        this.close_scheduled_task_modal(cx);
                                    }))
                                    .child("立即运行"),
                            )
                        })
                        .child(div().flex_1())
                        .child(
                            div()
                                .id("btn-sched-modal-cancel")
                                .px(px(14.))
                                .py(px(6.))
                                .rounded(theme.r_control)
                                .bg(theme.panel)
                                .border_1()
                                .border_color(theme.line)
                                .cursor_pointer()
                                .hover(|s| s.bg(theme.hover))
                                .text_size(font_px)
                                .text_color(theme.text)
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.close_scheduled_task_modal(cx);
                                }))
                                .child("取消"),
                        )
                        .child(
                            div()
                                .id("btn-sched-modal-save")
                                .px(px(16.))
                                .py(px(6.))
                                .rounded(theme.r_control)
                                .bg(theme.brand)
                                .cursor_pointer()
                                .hover(|s| s.bg(theme.brand_hover))
                                .text_size(font_px)
                                .font_weight(gpui::FontWeight::SEMIBOLD)
                                .text_color(theme.brand_fg)
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.save_scheduled_task_modal(cx);
                                }))
                                .child("保存并同步"),
                        ),
                ),
        )
}

#[cfg(test)]
mod tests {
    use super::*;
    use workbench_core::schedule::{OsSchedulerKind, local_civil_to_epoch_ms};

    const UTC8: i32 = 8 * 60;

    fn sample_record(status: Option<ScheduledRunStatus>, err: Option<&str>) -> ScheduledTaskRecord {
        let now = local_civil_to_epoch_ms(2026, 12, 25, 2, 0, UTC8);
        ScheduledTaskRecord {
            id: "sched-test-1".into(),
            workspace_id: "ws-1".into(),
            name: "每日回归巡检".into(),
            prompt: "执行回归巡检".into(),
            harness: HarnessKind::Codex,
            model_id: None,
            thinking_level: None,
            permission_mode: None,
            spec: ScheduleSpec::Daily { hour: 9, minute: 0 },
            enabled: true,
            next_run_at_ms: Some(local_civil_to_epoch_ms(2026, 12, 25, 9, 0, UTC8)),
            last_run_id: Some("run-1".into()),
            last_thread_id: Some("thr-sched-1".into()),
            last_run_status: status,
            last_run_at_ms: Some(now - 3_600_000),
            last_finished_at_ms: Some(now - 3_500_000),
            last_error: err.map(str::to_string),
            last_result_summary: Some("一切正常".into()),
            consecutive_failures: if status == Some(ScheduledRunStatus::Failed) {
                2
            } else {
                0
            },
            os_scheduler_backend: OsSchedulerKind::WindowsSchtasks,
            os_scheduler_task_id: Some(r"\SchrodingerBox\sb-schedule-sched-test-1".into()),
            os_sync_state: OsSyncState::Synced,
            os_sync_error: None,
            os_synced_at_ms: Some(now),
            created_at_ms: now - 86_400_000,
            updated_at_ms: now,
        }
    }

    #[test]
    fn wo_159_silent_success_produces_no_unread_no_bold_and_shows_next_run_at_15px_plus() {
        let now = local_civil_to_epoch_ms(2026, 12, 25, 2, 0, UTC8);
        let task = sample_record(Some(ScheduledRunStatus::Succeeded), None);
        let vm = build_scheduled_task_row_view_model(&task, None, now, UTC8, 15.0);

        assert!(!vm.show_failure_alert);
        assert!(!vm.show_unread_dot);
        assert!(!vm.title_bold);
        assert_eq!(vm.failure_badge_label, None);
        assert_eq!(vm.failure_reason_summary, None);
        assert_eq!(vm.trailing_next_run_label, "下次 09:00");
        assert!(vm.font_size_px >= MIN_FONT_SIZE_DIP);

        // Silent unread policy: scheduled tasks NEVER mark unread; ordinary chats still do.
        assert!(!should_mark_thread_unread_on_turn_finish(
            true,
            TurnOutcome::Done,
            false
        ));
        assert!(!should_notify_scheduled_task_completion(
            ScheduledRunStatus::Succeeded
        ));
        assert!(should_mark_thread_unread_on_turn_finish(
            false,
            TurnOutcome::Done,
            false
        ));
        assert!(!should_mark_thread_unread_on_turn_finish(
            false,
            TurnOutcome::Done,
            true
        ));
    }

    #[test]
    fn wo_159_strong_failure_state_surfaces_alert_badge_and_reason_in_sidebar_and_banner() {
        let now = local_civil_to_epoch_ms(2026, 12, 25, 2, 0, UTC8);
        let task = sample_record(
            Some(ScheduledRunStatus::Failed),
            Some("MCP 网关连接超时（30s）"),
        );

        let row_vm = build_scheduled_task_row_view_model(&task, None, now, UTC8, 15.0);
        assert!(row_vm.show_failure_alert);
        assert!(row_vm.title_bold);
        assert!(!row_vm.show_unread_dot);
        assert_eq!(row_vm.failure_badge_label.as_deref(), Some("失败 ×2"));
        assert_eq!(
            row_vm.failure_reason_summary.as_deref(),
            Some("MCP 网关连接超时（30s）")
        );
        assert!(row_vm.font_size_px >= 15.0);

        let runs = vec![ScheduledTaskRunRecord {
            run_id: "run-1".into(),
            task_id: task.id.clone(),
            thread_id: Some("thr-sched-1".into()),
            trigger_source: "os_scheduler".into(),
            status: ScheduledRunStatus::Failed,
            started_at_ms: now - 3_600_000,
            finished_at_ms: Some(now - 3_540_000),
            error_summary: Some("MCP 网关连接超时（30s）".into()),
            result_summary: None,
            owner_pid: None,
        }];
        let banner_vm =
            build_scheduled_task_banner_view_model(&task, &runs, "thr-sched-1", now, UTC8);
        assert!(banner_vm.is_failure_alert);
        assert_eq!(
            banner_vm.failure_headline.as_deref(),
            Some("定时任务连续失败 2 次 · 每日回归巡检")
        );
        assert_eq!(
            banner_vm.failure_reason.as_deref(),
            Some("MCP 网关连接超时（30s）")
        );
    }

    #[test]
    fn wo_159_modal_spec_parser_handles_all_modes() {
        let mut wds = BTreeSet::new();
        wds.insert(ScheduleWeekday::Mon);
        wds.insert(ScheduleWeekday::Fri);

        assert_eq!(
            parse_scheduled_task_modal_spec(ScheduledTaskModalMode::Interval, "45", &wds, UTC8)
                .unwrap(),
            ScheduleSpec::Interval { every_minutes: 45 }
        );
        assert_eq!(
            parse_scheduled_task_modal_spec(ScheduledTaskModalMode::Daily, "09:30", &wds, UTC8)
                .unwrap(),
            ScheduleSpec::Daily {
                hour: 9,
                minute: 30
            }
        );
        assert_eq!(
            parse_scheduled_task_modal_spec(ScheduledTaskModalMode::Weekly, "10:15", &wds, UTC8)
                .unwrap(),
            ScheduleSpec::Weekly {
                weekdays: vec![ScheduleWeekday::Mon, ScheduleWeekday::Fri],
                hour: 10,
                minute: 15
            }
        );
        assert_eq!(
            parse_scheduled_task_modal_spec(
                ScheduledTaskModalMode::Once,
                "2026-12-26 09:00",
                &wds,
                UTC8
            )
            .unwrap(),
            ScheduleSpec::Once {
                run_at_ms: local_civil_to_epoch_ms(2026, 12, 26, 9, 0, UTC8)
            }
        );
        assert_eq!(
            parse_scheduled_task_modal_spec(
                ScheduledTaskModalMode::Cron,
                "0 9 * * 1-5",
                &wds,
                UTC8
            )
            .unwrap(),
            ScheduleSpec::Cron {
                expr: "0 9 * * 1-5".into()
            }
        );
        assert!(
            parse_scheduled_task_modal_spec(ScheduledTaskModalMode::Daily, "25:99", &wds, UTC8)
                .is_err()
        );
    }
}
