//! Frameless C+A rail tool-call rows, adjacent tool-call group aggregation (`WO-005`),
//! and folded turn process timeline summaries (`WO-006` / `WO-021`).
//!
//! Exports pure aggregation functions (`ToolGroupKind`, `ToolGroupAggregateStatus`,
//! `summarize_tool_call_group`, `TurnProcessSummary`, `summarize_turn_process`) for direct
//! reuse by `207` (`features/transcript`) and renders lightweight NSH rail cards without
//! heavy outer shells or duplicate `on_key_down` bindings.

use std::rc::Rc;

use nsh_core::prelude::*;
use workbench_core::model::{
    ToolCallRecord, ToolPayload, ToolStatus, TranscriptItem, UnifiedDiffFile,
    extract_markdown_artifact_path,
};
use workbench_core::theme::ToolCategory;

use crate::contracts::{
    CardTargetContext, FeatureCtx, ReviewSubTab, RightPanelRoute, SessionSubTab, UiIntent,
};
use crate::theme::{NshTheme, current_theme, with_neutral_focus};

use super::diff::{render_diff_stat_pair, render_muted_diff_stat_pair, render_unified_diff_file};
use super::humor::{
    CollapsedProcessHumorContext, format_collapsed_tool_group_sentence,
    format_collapsed_turn_process_sentence, single_tool_rail_humor_copy,
};
use super::{
    CARD_RAIL_ROW_MIN_HEIGHT, CardIcon, CardRailSeverity, card_code_font_px, card_domain_store,
    card_rail_line_color, card_ui_font_px, copy_text_with_toast, render_card_rail_gutter,
    render_card_rail_stem, render_card_svg,
};

/// Hard limits for each user-requested tool output page, including the first one (`WO-037`).
pub const OUTPUT_PAGE_BYTES: usize = 32 * 1024;
const OUTPUT_PAGE_LINES: usize = 200;

/// Computes the UTF-8 safe byte end offset for one output page bounded by bytes & lines.
pub fn output_page_end(text: &str, start: usize) -> usize {
    let limit = text.floor_char_boundary(start.saturating_add(OUTPUT_PAGE_BYTES).min(text.len()));
    text[start..limit]
        .match_indices('\n')
        .nth(OUTPUT_PAGE_LINES - 1)
        .map_or(limit, |(i, _)| start + i + 1)
}

/// Extracts primary textual output from a [`ToolPayload`] (empty for `Diff`).
pub fn output_text(payload: &ToolPayload) -> &str {
    match payload {
        ToolPayload::Command { output, .. } => output,
        ToolPayload::ReadResult { preview, .. } => preview,
        ToolPayload::Text { detail } => detail,
        ToolPayload::Diff { .. } => "",
    }
}

/// Computes the failure summary label for a failed tool call (`None` for non-failed calls).
pub fn failure_label(record: &ToolCallRecord) -> Option<String> {
    if record.status != ToolStatus::Failed {
        return None;
    }
    Some(match &record.payload {
        ToolPayload::Command {
            exit_code: Some(code),
            ..
        } => format!("退出码 {code}"),
        ToolPayload::Command { .. } => "失败或中断 · 无退出码".into(),
        _ => "失败或中断".into(),
    })
}

/// Computes `(verb, object)` for a single tool call row in restrained technical mode.
pub fn tool_sentence(record: &ToolCallRecord) -> (&'static str, String) {
    let verb = match ToolGroupKind::from_record(record) {
        ToolGroupKind::Read => "读取",
        ToolGroupKind::Edit => "编辑",
        ToolGroupKind::Exec => "运行",
        ToolGroupKind::Agent => "调用",
        ToolGroupKind::Web => "检索",
        ToolGroupKind::Reasoning => "思考",
    };
    let object = match &record.payload {
        ToolPayload::ReadResult { path, .. } => path.clone(),
        ToolPayload::Diff { files } if !files.is_empty() => files[0].path.clone(),
        ToolPayload::Command { command, .. } if !command.is_empty() => command
            .lines()
            .next()
            .unwrap_or_default()
            .chars()
            .take(160)
            .collect(),
        _ => record
            .collapsed_summary()
            .trim_start_matches(verb)
            .trim()
            .to_string(),
    };
    (
        verb,
        if object.is_empty() {
            record.tool_name.clone()
        } else {
            object
        },
    )
}

/// Produces a lightweight header-only clone of a [`ToolCallRecord`] without duplicating large
/// command output or diff hunks (`WO-037`).
pub fn tool_header(record: &ToolCallRecord) -> ToolCallRecord {
    let payload = match &record.payload {
        ToolPayload::Command {
            command, exit_code, ..
        } => ToolPayload::Command {
            command: command.chars().take(160).collect(),
            exit_code: *exit_code,
            output: String::new(),
            cwd: None,
        },
        ToolPayload::Diff { files } => ToolPayload::Diff {
            files: files
                .iter()
                .map(|file| UnifiedDiffFile {
                    path: file.path.clone(),
                    additions: file.additions,
                    deletions: file.deletions,
                    confirmed: file.confirmed,
                    hunks: Vec::new(),
                })
                .collect(),
        },
        ToolPayload::ReadResult { path, .. } => ToolPayload::ReadResult {
            path: path.clone(),
            line_range: None,
            preview: String::new(),
        },
        ToolPayload::Text { .. } => ToolPayload::Text {
            detail: String::new(),
        },
    };
    ToolCallRecord {
        id: record.id.clone(),
        category: record.category,
        tool_name: record.tool_name.clone(),
        summary: record.summary.chars().take(240).collect(),
        status: record.status,
        line_count: record.line_count,
        duration_ms: record.duration_ms,
        payload,
        expanded: record.expanded,
    }
}

/// Computes the rail severity for a single [`ToolCallRecord`].
pub fn tool_record_rail_severity(record: &ToolCallRecord) -> CardRailSeverity {
    match record.status {
        ToolStatus::Failed => CardRailSeverity::Error,
        ToolStatus::Running => CardRailSeverity::Warning,
        ToolStatus::Succeeded => CardRailSeverity::Neutral,
    }
}

/// Visual/semantic bucket for one item inside a collapsed or expanded tool-call group.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ToolGroupKind {
    Reasoning,
    Exec,
    Read,
    Edit,
    Web,
    Agent,
}

impl ToolGroupKind {
    pub fn from_record(record: &ToolCallRecord) -> Self {
        if record.tool_name.eq_ignore_ascii_case("reasoning") {
            Self::Reasoning
        } else {
            match record.category {
                ToolCategory::Read => Self::Read,
                ToolCategory::Edit => Self::Edit,
                ToolCategory::Exec => Self::Exec,
                ToolCategory::Web => Self::Web,
                ToolCategory::Agent => Self::Agent,
            }
        }
    }

    pub const fn icon(self) -> CardIcon {
        match self {
            Self::Reasoning => CardIcon::Sparkles,
            Self::Exec => CardIcon::Terminal,
            Self::Read => CardIcon::FileText,
            Self::Edit => CardIcon::Pencil,
            Self::Web => CardIcon::Globe,
            Self::Agent => CardIcon::Bot,
        }
    }

    pub const fn count_noun(self) -> &'static str {
        match self {
            Self::Reasoning => "次思考",
            Self::Exec => "次命令",
            Self::Read => "次读文件",
            Self::Edit => "次编辑",
            Self::Web => "次检索",
            Self::Agent => "次代理",
        }
    }
}

/// Aggregate execution status for a merged tool-call group (`WO-005` / `WO-067`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ToolGroupAggregateStatus {
    Running,
    AllFailed,
    PartialError,
    AllSucceeded,
}

impl ToolGroupAggregateStatus {
    pub const fn from_counts(active: usize, failed: usize, succeeded: usize) -> Self {
        if active > 0 {
            Self::Running
        } else if failed == 0 {
            Self::AllSucceeded
        } else if succeeded == 0 {
            Self::AllFailed
        } else {
            Self::PartialError
        }
    }
}

/// Resolved presentation status for a tool group or turn process header (`WO-067` / `WO-095`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SummaryStatus {
    pub outcome: ToolGroupAggregateStatus,
    pub running_count: usize,
    pub failed_count: usize,
    pub waiting_user: bool,
    pub should_pulse: bool,
}

impl SummaryStatus {
    pub const fn new(
        aggregate: ToolGroupAggregateStatus,
        running_count: usize,
        failed_count: usize,
    ) -> Self {
        let waiting_user =
            matches!(aggregate, ToolGroupAggregateStatus::Running) && running_count == 0;
        Self::with_live(aggregate, running_count, failed_count, waiting_user, false)
    }

    pub const fn with_live(
        aggregate: ToolGroupAggregateStatus,
        running_count: usize,
        failed_count: usize,
        waiting_user: bool,
        turn_is_live: bool,
    ) -> Self {
        if turn_is_live {
            return Self {
                outcome: ToolGroupAggregateStatus::Running,
                running_count,
                failed_count,
                waiting_user,
                should_pulse: true,
            };
        }
        let should_pulse = matches!(aggregate, ToolGroupAggregateStatus::Running);
        let outcome = if should_pulse && failed_count > 0 {
            ToolGroupAggregateStatus::PartialError
        } else {
            aggregate
        };
        Self {
            outcome,
            running_count,
            failed_count,
            waiting_user,
            should_pulse,
        }
    }

    pub const fn severity(self) -> CardRailSeverity {
        match self.outcome {
            ToolGroupAggregateStatus::AllSucceeded => CardRailSeverity::Neutral,
            ToolGroupAggregateStatus::AllFailed => CardRailSeverity::Error,
            ToolGroupAggregateStatus::PartialError | ToolGroupAggregateStatus::Running => {
                CardRailSeverity::Warning
            }
        }
    }

    pub fn icon(self, theme: &NshTheme, active_icon: CardIcon, quiet: bool) -> (CardIcon, Hsla) {
        match self.outcome {
            ToolGroupAggregateStatus::AllSucceeded => (
                CardIcon::CircleCheck,
                if quiet {
                    theme.signal_success.opacity(0.75)
                } else {
                    theme.signal_success
                },
            ),
            ToolGroupAggregateStatus::AllFailed => (CardIcon::CircleX, theme.signal_error),
            ToolGroupAggregateStatus::PartialError => (CardIcon::CircleAlert, theme.signal_pending),
            ToolGroupAggregateStatus::Running => (
                active_icon,
                if self.waiting_user {
                    theme.signal_pending
                } else {
                    theme.signal_running
                },
            ),
        }
    }

    pub fn badge(self, theme: &NshTheme, failure_label: Option<&str>) -> Option<(String, Hsla)> {
        let failed = self.failed_count;
        match self.outcome {
            ToolGroupAggregateStatus::AllSucceeded => None,
            ToolGroupAggregateStatus::AllFailed => {
                let label = match (failed, failure_label) {
                    (1, Some(label)) => label.to_owned(),
                    _ => format!("{failed} 条失败"),
                };
                Some((label, theme.signal_error_ink))
            }
            ToolGroupAggregateStatus::PartialError => {
                Some((format!("{failed} 条失败"), theme.signal_pending))
            }
            ToolGroupAggregateStatus::Running => {
                if self.waiting_user {
                    Some(("等待交互".into(), theme.signal_pending))
                } else {
                    match self.running_count {
                        0 | 1 => Some(("运行中".into(), theme.signal_running_ink)),
                        n => Some((format!("运行中 {n}"), theme.signal_running_ink)),
                    }
                }
            }
        }
    }

    fn render_badge(
        self,
        theme: &NshTheme,
        failure: Option<&(String, String)>,
    ) -> Option<AnyElement> {
        let ui_px = card_ui_font_px(theme);
        self.badge(theme, failure.map(|(_, label)| label.as_str()))
            .map(|(label, color)| {
                text(SharedString::from(label))
                    .text_size(px(ui_px))
                    .text_color(color)
                    .flex_shrink_0()
                    .into_element()
            })
    }
}

/// Precomputed summary & visual metadata for a consecutive group of tool calls (`WO-005`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToolCallGroupSummary {
    pub total_count: usize,
    pub running_count: usize,
    pub failed_count: usize,
    pub succeeded_count: usize,
    pub status: ToolGroupAggregateStatus,
    pub distinct_kinds: Vec<ToolGroupKind>,
    pub category_breakdown: String,
    pub headline: String,
    pub subtitle: String,
    pub active_tool_name: Option<String>,
    pub first_failed_id: Option<String>,
    pub first_failed_reason: Option<String>,
    pub diff_stats: Option<(usize, usize)>,
    pub total_duration_label: Option<String>,
}

impl ToolCallGroupSummary {
    pub const fn display_status(&self) -> SummaryStatus {
        self.display_status_for_live(false, false)
    }

    pub const fn display_status_for_live(
        &self,
        turn_is_live: bool,
        waiting_user: bool,
    ) -> SummaryStatus {
        let effective_waiting = turn_is_live && waiting_user;
        SummaryStatus::with_live(
            self.status,
            self.running_count,
            self.failed_count,
            effective_waiting,
            turn_is_live,
        )
    }
}

fn format_group_duration_ms(ms: u64) -> String {
    if ms < 1000 {
        format!("{ms}ms")
    } else if ms.is_multiple_of(1000) {
        format!("{}s", ms / 1000)
    } else {
        format!("{:.1}s", (ms as f64) / 1000.0)
    }
}

/// Builds the restrained technical summary sentence for a consecutive tool-call group.
pub fn group_sentence(records: &[ToolCallRecord]) -> String {
    let mut kinds = Vec::<(ToolGroupKind, usize)>::new();
    for r in records {
        let kind = ToolGroupKind::from_record(r);
        if let Some((_, count)) = kinds.iter_mut().find(|(k, _)| *k == kind) {
            *count += 1;
        } else {
            kinds.push((kind, 1));
        }
    }
    kinds
        .into_iter()
        .map(|(k, n)| match k {
            ToolGroupKind::Read => format!("读取 {n} 个文件"),
            ToolGroupKind::Edit => format!("编辑 {n} 次"),
            ToolGroupKind::Exec => format!("运行 {n} 条命令"),
            ToolGroupKind::Web => format!("检索 {n} 次"),
            ToolGroupKind::Agent => format!("调用 {n} 次代理"),
            ToolGroupKind::Reasoning => format!("思考 {n} 次"),
        })
        .collect::<Vec<_>>()
        .join(" · ")
}

/// Aggregates counts, category breakdown, latest live/failed action, diff stats, and duration
/// for a group of consecutive [`ToolCallRecord`]s (`WO-005`).
pub fn summarize_tool_call_group(records: &[ToolCallRecord]) -> ToolCallGroupSummary {
    let total_count = records.len();
    let mut running_count = 0usize;
    let mut failed_count = 0usize;
    let mut succeeded_count = 0usize;
    let mut distinct_kinds: Vec<ToolGroupKind> = Vec::new();
    let mut kind_counts: Vec<(ToolGroupKind, usize)> = Vec::new();
    let mut total_add = 0usize;
    let mut total_del = 0usize;
    let mut has_diff = false;
    let mut total_duration_ms = 0u64;
    let mut has_duration = false;
    let mut latest_running: Option<&ToolCallRecord> = None;
    let mut first_failed: Option<&ToolCallRecord> = None;
    let mut latest_failed: Option<&ToolCallRecord> = None;

    for record in records {
        match record.status {
            ToolStatus::Running => {
                running_count += 1;
                latest_running = Some(record);
            }
            ToolStatus::Failed => {
                failed_count += 1;
                if first_failed.is_none() {
                    first_failed = Some(record);
                }
                latest_failed = Some(record);
            }
            ToolStatus::Succeeded => {
                succeeded_count += 1;
            }
        }
        let kind = ToolGroupKind::from_record(record);
        if let Some((_, count)) = kind_counts.iter_mut().find(|(k, _)| *k == kind) {
            *count += 1;
        } else {
            distinct_kinds.push(kind);
            kind_counts.push((kind, 1));
        }
        if let Some((add, del)) = record.diff_stats() {
            has_diff = true;
            total_add += add;
            total_del += del;
        }
        if let Some(ms) = record.duration_ms {
            has_duration = true;
            total_duration_ms = total_duration_ms.saturating_add(ms);
        }
    }

    let status =
        ToolGroupAggregateStatus::from_counts(running_count, failed_count, succeeded_count);

    let category_breakdown = kind_counts
        .iter()
        .map(|(kind, count)| format!("{count} {}", kind.count_noun()))
        .collect::<Vec<_>>()
        .join(" · ");

    let (headline, subtitle, active_tool_name) = match status {
        ToolGroupAggregateStatus::Running => {
            let active = latest_running.expect("running_count > 0");
            let active_summary = active.collapsed_summary();
            let sub = if !active_summary.is_empty() && !category_breakdown.is_empty() {
                format!("{active_summary} · {category_breakdown}")
            } else if !active_summary.is_empty() {
                active_summary
            } else {
                category_breakdown.clone()
            };
            (
                format!("正在执行 {total_count} 项工具调用"),
                sub,
                Some(active.tool_name.clone()),
            )
        }
        ToolGroupAggregateStatus::AllFailed | ToolGroupAggregateStatus::PartialError => {
            let failed = latest_failed.expect("failed_count > 0");
            let failed_summary = failed.collapsed_summary();
            let sub = if !failed_summary.is_empty() {
                format!(
                    "失败：{} {} · {category_breakdown}",
                    failed.tool_name, failed_summary
                )
            } else {
                format!("失败：{} · {category_breakdown}", failed.tool_name)
            };
            (
                format!("{total_count} 项工具调用 · {failed_count} 项失败"),
                sub,
                None,
            )
        }
        ToolGroupAggregateStatus::AllSucceeded => {
            let latest_hint = records
                .last()
                .map(ToolCallRecord::collapsed_summary)
                .filter(|s| !s.is_empty());
            let sub = if kind_counts.len() == 1
                && let Some(hint) = latest_hint
            {
                format!("{category_breakdown} · {hint}")
            } else {
                category_breakdown.clone()
            };
            (format!("已执行 {total_count} 项工具调用"), sub, None)
        }
    };

    let first_failed_id = first_failed.map(|r| r.id.clone());
    let first_failed_reason = first_failed.map(|r| {
        let s = r.collapsed_summary();
        if s.is_empty() {
            r.tool_name.clone()
        } else {
            format!("{} · {s}", r.tool_name)
        }
    });

    ToolCallGroupSummary {
        total_count,
        running_count,
        failed_count,
        succeeded_count,
        status,
        distinct_kinds,
        category_breakdown,
        headline,
        subtitle,
        active_tool_name,
        first_failed_id,
        first_failed_reason,
        diff_stats: has_diff.then_some((total_add, total_del)),
        total_duration_label: has_duration.then(|| format_group_duration_ms(total_duration_ms)),
    }
}

/// Precomputed summary metadata for a completed or live turn's folded thinking & execution
/// process (`WO-006`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TurnProcessSummary {
    pub failure: Option<(String, String)>,
    pub total_steps: usize,
    pub reasoning_count: usize,
    pub tool_count: usize,
    pub intermediate_text_count: usize,
    pub interaction_count: usize,
    pub notice_count: usize,
    pub failed_count: usize,
    pub succeeded_count: usize,
    pub running_count: usize,
    pub pending_interaction_count: usize,
    pub distinct_kinds: Vec<ToolGroupKind>,
    pub breakdown: String,
    pub diff_stats: Option<(usize, usize)>,
    pub total_duration_label: Option<String>,
}

impl TurnProcessSummary {
    pub const fn display_status(&self) -> SummaryStatus {
        self.display_status_for_live(false)
    }

    pub const fn display_status_for_live(&self, turn_is_live: bool) -> SummaryStatus {
        self.display_status_for_live_with_waiting(turn_is_live, false)
    }

    pub const fn display_status_for_live_with_waiting(
        &self,
        turn_is_live: bool,
        waiting_user: bool,
    ) -> SummaryStatus {
        let effective_waiting =
            self.pending_interaction_count > 0 || (turn_is_live && waiting_user);
        let aggregate = ToolGroupAggregateStatus::from_counts(
            self.running_count + (effective_waiting as usize),
            self.failed_count,
            self.succeeded_count,
        );
        SummaryStatus::with_live(
            aggregate,
            self.running_count,
            self.failed_count,
            effective_waiting,
            turn_is_live,
        )
    }

    pub const fn humor_context(&self) -> CollapsedProcessHumorContext {
        let only_reasoning = self.reasoning_count > 0
            && self.tool_count == 0
            && self.intermediate_text_count == 0
            && self.interaction_count == 0
            && self.notice_count == 0;
        CollapsedProcessHumorContext {
            waiting_user: self.pending_interaction_count > 0,
            only_reasoning,
        }
    }
}

/// Aggregates reasoning, tool calls, intermediate assistant notes, interactions, diff stats, and
/// duration across all items inside one turn's folded process range (`WO-006`).
pub fn summarize_turn_process(items: &[TranscriptItem]) -> TurnProcessSummary {
    let total_steps = items.len();
    let mut reasoning_count = 0usize;
    let mut tool_count = 0usize;
    let mut intermediate_text_count = 0usize;
    let mut interaction_count = 0usize;
    let mut notice_count = 0usize;
    let mut failed_count = 0usize;
    let mut succeeded_count = 0usize;
    let mut running_count = 0usize;
    let mut pending_interaction_count = 0usize;
    let mut distinct_kinds: Vec<ToolGroupKind> = Vec::new();
    let mut kind_counts: Vec<(ToolGroupKind, usize)> = Vec::new();
    let mut total_add = 0usize;
    let mut total_del = 0usize;
    let mut has_diff = false;
    let mut total_duration_ms = 0u64;
    let mut has_duration = false;

    for item in items {
        match item {
            TranscriptItem::ToolCall(record) => {
                match record.status {
                    ToolStatus::Failed => failed_count += 1,
                    ToolStatus::Running => running_count += 1,
                    ToolStatus::Succeeded => succeeded_count += 1,
                }
                let kind = ToolGroupKind::from_record(record);
                if kind == ToolGroupKind::Reasoning {
                    reasoning_count += 1;
                } else {
                    tool_count += 1;
                }
                if let Some((_, count)) = kind_counts.iter_mut().find(|(k, _)| *k == kind) {
                    *count += 1;
                } else {
                    distinct_kinds.push(kind);
                    kind_counts.push((kind, 1));
                }
                if let Some((add, del)) = record.diff_stats() {
                    has_diff = true;
                    total_add += add;
                    total_del += del;
                }
                if let Some(ms) = record.duration_ms {
                    has_duration = true;
                    total_duration_ms = total_duration_ms.saturating_add(ms);
                }
            }
            TranscriptItem::AssistantMessage { .. } => {
                intermediate_text_count += 1;
            }
            TranscriptItem::Interaction { card, .. } => {
                interaction_count += 1;
                if card.is_pending() {
                    pending_interaction_count += 1;
                }
            }
            TranscriptItem::SystemNotice { .. } => {
                notice_count += 1;
            }
            TranscriptItem::UserMessage { .. } => {}
        }
    }

    let mut parts: Vec<String> = kind_counts
        .iter()
        .map(|(kind, count)| format!("{count} {}", kind.count_noun()))
        .collect();
    if intermediate_text_count > 0 {
        parts.push(format!("{intermediate_text_count} 条过程说明"));
    }
    if interaction_count > 0 {
        parts.push(format!("{interaction_count} 次交互"));
    }
    if notice_count > 0 {
        parts.push(format!("{notice_count} 条状态提示"));
    }
    let breakdown = parts.join(" · ");

    TurnProcessSummary {
        failure: items.iter().rev().find_map(|item| match item {
            TranscriptItem::ToolCall(r) => failure_label(r).map(|label| (r.id.clone(), label)),
            _ => None,
        }),
        total_steps,
        reasoning_count,
        tool_count,
        intermediate_text_count,
        interaction_count,
        notice_count,
        failed_count,
        succeeded_count,
        running_count,
        pending_interaction_count,
        distinct_kinds,
        breakdown,
        diff_stats: has_diff.then_some((total_add, total_del)),
        total_duration_label: has_duration.then(|| format_group_duration_ms(total_duration_ms)),
    }
}

/// Renders one standalone tool-call card in the C+A rail style (`M0-08` / `WO-021`).
pub fn render_tool_call_card(
    cx: &FeatureCtx,
    theme: &NshTheme,
    target: &CardTargetContext,
    record: &ToolCallRecord,
    waiting_user: bool,
) -> AnyElement {
    render_tool_call_rail_item(cx, theme, target, record, None, false, waiting_user)
}

fn tool_expand_key(target: &CardTargetContext, tool_id: &str) -> String {
    match target.host_id.as_deref() {
        Some(host) => format!("remote:{host}:{}:{tool_id}", target.thread_id),
        None => format!("local:{}:{tool_id}", target.thread_id),
    }
}

fn diff_expand_key(target: &CardTargetContext, tool_id: &str, path: &str) -> String {
    format!("diff:{}:{path}", tool_expand_key(target, tool_id))
}

#[allow(clippy::too_many_arguments)]
fn render_tool_call_rail_item(
    cx: &FeatureCtx,
    theme: &NshTheme,
    target: &CardTargetContext,
    record: &ToolCallRecord,
    group_rail: Option<(bool, bool, Hsla)>,
    is_search_hit: bool,
    waiting_user: bool,
) -> AnyElement {
    let domain = card_domain_store(&cx.store);
    let expand_key = tool_expand_key(target, &record.id);
    let expanded = domain.is_tool_expanded(&expand_key, record.expanded);
    let humorous = cx.store.preferences.get().humorous_process_copy;

    let mut effective_record = record.clone();
    effective_record.expanded = expanded;

    let kind = ToolGroupKind::from_record(&effective_record);
    let humor_quip = single_tool_rail_humor_copy(&effective_record, humorous, waiting_user);
    let (verb, object) = tool_sentence(&effective_record);
    let failure = failure_label(&effective_record);
    let diff_stats = effective_record.diff_stats();
    let item_severity = tool_record_rail_severity(&effective_record);
    let item_line_color = card_rail_line_color(item_severity, theme);

    let (connect_top, connect_below, line_color) = match group_rail {
        Some((top, bottom, color)) => (top, bottom, color),
        None => (false, false, item_line_color),
    };
    let header_connect_bottom = expanded || connect_below;
    let body_rail_color = if group_rail.is_some() {
        line_color
    } else {
        item_line_color
    };

    let (icon_kind, icon_color) = match effective_record.status {
        ToolStatus::Failed => (CardIcon::CircleX, theme.signal_error),
        ToolStatus::Running => (kind.icon(), theme.signal_running),
        ToolStatus::Succeeded => (kind.icon(), theme.text_muted),
    };
    let icon_el = render_card_svg(icon_kind, 14.0, icon_color);

    let ui_px = card_ui_font_px(theme);
    let ui_lh = theme.typo.ui_line_height.max(ui_px + 5.0);
    let code_px = card_code_font_px(theme);
    let code_lh = theme.typo.code_line_height.max(code_px + 6.0);
    let mono = theme.fonts.mono_stack.clone();
    let hover_bg = theme.hover;
    let active_bg = theme.active;

    let domain_toggle = Rc::clone(&domain);
    let key_toggle = expand_key.clone();
    let default_exp = record.expanded;

    let artifact_preview_path = extract_markdown_artifact_path(&effective_record);
    let preview_cx = cx.clone();

    let header_row = with_neutral_focus(
        view()
            .test_id(&format!("tool-card-hdr-{}", record.id))
            .w_full()
            .rounded(theme.r_control)
            .cursor_pointer()
            .hover(move |s| s.bg(hover_bg))
            .active(move |s| s.bg(active_bg))
            .on_press(move || {
                domain_toggle.toggle_tool_expanded(&key_toggle, default_exp);
            })
            .flex()
            .flex_row()
            .items_stretch()
            .child(render_card_rail_gutter(
                icon_el,
                connect_top,
                header_connect_bottom,
                line_color,
            ))
            .child(
                view()
                    .flex_1()
                    .min_w(px(0.))
                    .min_h(px(CARD_RAIL_ROW_MIN_HEIGHT))
                    .pr(px(6.))
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(8.))
                    .when_some(humor_quip, |row, quip| {
                        row.child(
                            text(quip)
                                .flex_1()
                                .min_w(px(0.))
                                .truncate()
                                .text_size(px(ui_px))
                                .line_height(px(ui_lh))
                                .text_color(theme.text_faint),
                        )
                    })
                    .when(humor_quip.is_none(), |row| {
                        row.child(
                            text(verb)
                                .text_size(px(ui_px))
                                .line_height(px(ui_lh))
                                .text_color(theme.text_faint)
                                .flex_shrink_0(),
                        )
                        .child(
                            text(SharedString::from(object))
                                .flex_1()
                                .min_w(px(0.))
                                .truncate()
                                .font_family(mono.clone())
                                .text_size(px(code_px))
                                .line_height(px(code_lh))
                                .text_color(
                                    if expanded || effective_record.status == ToolStatus::Failed {
                                        theme.text_muted
                                    } else {
                                        theme.text_faint
                                    },
                                ),
                        )
                    })
                    .when_some(diff_stats, |row, (add, del)| {
                        row.child(render_muted_diff_stat_pair(theme, add, del))
                    })
                    .when_some(failure, |row, label| {
                        row.child(
                            text(SharedString::from(label))
                                .flex_shrink_0()
                                .text_size(px(ui_px))
                                .line_height(px(ui_lh))
                                .text_color(theme.signal_error_ink),
                        )
                        .when(!expanded, |r| {
                            r.child(
                                text("查看输出")
                                    .flex_shrink_0()
                                    .text_size(px(ui_px))
                                    .line_height(px(ui_lh))
                                    .text_color(theme.brand),
                            )
                        })
                    })
                    .when_some(effective_record.duration_label(), |row, stat| {
                        row.child(
                            text(SharedString::from(stat))
                                .flex_shrink_0()
                                .font_family(mono.clone())
                                .text_size(px(ui_px))
                                .line_height(px(ui_lh))
                                .text_color(theme.text_faint),
                        )
                    })
                    .when_some(artifact_preview_path, |row, md_path| {
                        let btn_cx = preview_cx.clone();
                        row.child(with_neutral_focus(
                            view()
                                .test_id(&format!("tool-card-preview-{}", record.id))
                                .min_h(px(28.))
                                .px(px(8.))
                                .rounded(theme.r_chip)
                                .bg(theme.inset)
                                .border_1()
                                .border_color(theme.line)
                                .cursor_pointer()
                                .hover(move |s| s.bg(hover_bg))
                                .active(move |s| s.bg(active_bg))
                                .flex()
                                .flex_row()
                                .items_center()
                                .gap(px(4.))
                                .flex_shrink_0()
                                .on_press(move || {
                                    btn_cx.dispatch(UiIntent::Custom {
                                        domain: "workspace",
                                        action: "open_artifact_preview".to_owned(),
                                        payload: Some(md_path.clone()),
                                    });
                                })
                                .child(render_card_svg(CardIcon::FileText, 13.0, theme.text_muted))
                                .child(
                                    text("预览")
                                        .text_size(px(ui_px))
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(theme.text),
                                ),
                            theme,
                        ))
                    })
                    .child(render_tool_status_cluster(
                        theme,
                        effective_record.status,
                        expanded,
                    )),
            ),
        theme,
    );

    let expanded_body = if expanded {
        Some(
            view()
                .w_full()
                .flex()
                .flex_row()
                .items_stretch()
                .child(render_card_rail_stem(body_rail_color, true, connect_below))
                .child(
                    view()
                        .flex_1()
                        .min_w(px(0.))
                        .pt(px(2.))
                        .pb(px(4.))
                        .child(render_tool_body(cx, theme, target, &effective_record)),
                )
                .into_element(),
        )
    } else {
        None
    };

    view()
        .test_id(&format!("tool-card-{}", record.id))
        .w_full()
        .flex()
        .flex_col()
        .gap(px(2.))
        .when(is_search_hit, |el| {
            el.rounded(theme.r_shell)
                .border_1()
                .border_color(theme.search_match_border())
                .py(px(2.))
        })
        .child(header_row)
        .when_some(expanded_body, |card, body| card.child(body))
        .into_element()
}

fn render_tool_status_cluster(theme: &NshTheme, status: ToolStatus, expanded: bool) -> AnyElement {
    let ui_px = card_ui_font_px(theme);
    view()
        .flex()
        .flex_row()
        .items_center()
        .gap(px(6.))
        .flex_shrink_0()
        .when(status == ToolStatus::Running, |el| {
            el.child(
                text(status.label())
                    .text_size(px(ui_px))
                    .text_color(theme.signal_running_ink),
            )
        })
        .when(status == ToolStatus::Failed, |el| {
            el.child(
                text(status.label())
                    .text_size(px(ui_px))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(theme.signal_error_ink),
            )
        })
        .child(render_card_svg(
            if expanded {
                CardIcon::ChevronDown
            } else {
                CardIcon::ChevronRight
            },
            13.0,
            if expanded {
                theme.text_muted
            } else {
                theme.text_faint
            },
        ))
        .into_element()
}

fn render_tool_body(
    cx: &FeatureCtx,
    theme: &NshTheme,
    target: &CardTargetContext,
    record: &ToolCallRecord,
) -> AnyElement {
    let ui_px = card_ui_font_px(theme);
    let code_px = card_code_font_px(theme);
    let code_lh = theme.typo.code_line_height.max(code_px + 6.0);
    let mono = theme.fonts.mono_stack.clone();
    let hover_bg = theme.hover;
    let active_bg = theme.active;
    let domain = card_domain_store(&cx.store);

    if let ToolPayload::Diff { files } = &record.payload {
        let is_local = target.host_id.is_none();
        let confirmed_count = files.iter().filter(|f| f.confirmed).count();
        let can_open_changes =
            is_local && record.status == ToolStatus::Succeeded && confirmed_count > 0;
        let open_cx = cx.clone();

        let file_views: Vec<AnyElement> = files
            .iter()
            .enumerate()
            .map(|(i, file)| {
                let full_key = diff_expand_key(target, &record.id, &file.path);
                let show_all = domain.is_diff_full_expanded(&full_key);
                let dom_clone = Rc::clone(&domain);
                let key_clone = full_key.clone();
                render_unified_diff_file(
                    theme,
                    &cx.store,
                    &format!("tool-diff-{}-{i}", record.id),
                    file,
                    false,
                    None,
                    false,
                    show_all,
                    Some(Rc::new(move || {
                        dom_clone.toggle_diff_full_expanded(&key_clone);
                    })),
                )
            })
            .collect();

        return view()
            .test_id(&format!("tool-diffs-{}", record.id))
            .w_full()
            .rounded(theme.r_control)
            .bg(theme.inset)
            .border_1()
            .border_color(theme.line)
            .overflow_hidden()
            .p(px(10.))
            .flex()
            .flex_col()
            .gap(px(8.))
            .when(can_open_changes, |col| {
                col.child(
                    view()
                        .flex()
                        .flex_row()
                        .items_center()
                        .justify_between()
                        .gap(px(8.))
                        .child(
                            text(SharedString::from(format!(
                                "已确认改动 {confirmed_count} 个文件"
                            )))
                            .text_size(px(ui_px))
                            .text_color(theme.text_muted),
                        )
                        .child(with_neutral_focus(
                            view()
                                .test_id(&format!("btn-tool-open-changes-{}", record.id))
                                .px(px(10.))
                                .min_h(px(28.))
                                .rounded(theme.r_control)
                                .bg(theme.raised)
                                .border_1()
                                .border_color(theme.line)
                                .cursor_pointer()
                                .hover(move |s| s.bg(hover_bg))
                                .active(move |s| s.bg(active_bg))
                                .flex()
                                .items_center()
                                .on_press(move || {
                                    open_cx.dispatch(UiIntent::OpenRightRoute(
                                        RightPanelRoute::Review(ReviewSubTab::Diff),
                                    ));
                                })
                                .child(
                                    text("看改动 ↗").text_size(px(ui_px)).text_color(theme.text),
                                ),
                            theme,
                        )),
                )
            })
            .children(file_views)
            .into_element();
    }

    let raw_text = output_text(&record.payload);
    let page_key = tool_expand_key(target, &record.id);
    let shown_budget = domain.tool_output_budget(&page_key);
    let end = if shown_budget == 0 {
        output_page_end(raw_text, 0)
    } else {
        raw_text.floor_char_boundary(shown_budget.min(raw_text.len()))
    };
    let visible = &raw_text[..end];
    let more = end < raw_text.len();
    let lines_count = visible.lines().count();

    let header = match &record.payload {
        ToolPayload::Command {
            command,
            cwd,
            exit_code,
            ..
        } => {
            let mut h = format!(
                "$ {}",
                &command[..command.floor_char_boundary(command.len().min(4096))]
            );
            if let Some(dir) = cwd {
                h.push_str(&format!("  ·  {dir}"));
            }
            if let Some(code) = exit_code {
                h.push_str(&format!("  ·  exit {code}"));
            }
            Some(h)
        }
        ToolPayload::ReadResult {
            path, line_range, ..
        } => Some(format!(
            "{path}  {}",
            line_range.as_deref().unwrap_or_default()
        )),
        _ => None,
    };

    let next_end = if more {
        output_page_end(raw_text, end)
    } else {
        end
    };
    let dom_more = Rc::clone(&domain);
    let key_more = page_key.clone();

    let copy_store = Rc::clone(&cx.store);
    let copy_key = format!("tool-copy:{}", record.id);
    let copy_text = visible.to_owned();
    let bg_cx = cx.clone();
    let show_bg_link = record.category == ToolCategory::Agent && target.host_id.is_none();

    view()
        .test_id(&format!("tool-body-{}", record.id))
        .w_full()
        .rounded(theme.r_control)
        .bg(theme.inset)
        .border_1()
        .border_color(theme.line)
        .overflow_hidden()
        .flex()
        .flex_col()
        .when_some(header, |el, h| {
            el.child(
                scroll().horizontal().w_full().child(
                    view().px(px(12.)).py(px(6.)).child(
                        text(SharedString::from(h))
                            .font_family(mono.clone())
                            .text_size(px(code_px))
                            .line_height(px(code_lh))
                            .whitespace_nowrap()
                            .text_color(theme.text_muted),
                    ),
                ),
            )
        })
        .child(
            scroll().w_full().max_h(px(220.)).child(
                view().w_full().px(px(12.)).py(px(6.)).child(
                    text(SharedString::from(if visible.is_empty() {
                        "（无输出）".to_owned()
                    } else {
                        visible.to_owned()
                    }))
                    .font_family(mono)
                    .text_size(px(code_px))
                    .line_height(px(code_lh))
                    .text_color(theme.text),
                ),
            ),
        )
        .child(
            view()
                .min_h(px(34.))
                .px(px(12.))
                .py(px(4.))
                .border_t_1()
                .border_color(theme.line)
                .bg(theme.inset)
                .flex()
                .flex_row()
                .flex_wrap()
                .items_center()
                .gap(px(12.))
                .child(
                    text(SharedString::from(if more {
                        format!("已显示 {lines_count} 行 · {end} B（已截断）")
                    } else {
                        format!("已显示 {lines_count} 行 · {end} B")
                    }))
                    .flex_1()
                    .min_w(px(0.))
                    .truncate()
                    .text_size(px(ui_px))
                    .text_color(theme.text_muted),
                )
                .when(show_bg_link, |el| {
                    el.child(with_neutral_focus(
                        view()
                            .test_id(&format!("btn-tool-bg-{}", record.id))
                            .cursor_pointer()
                            .px(px(6.))
                            .py(px(2.))
                            .rounded(theme.r_chip)
                            .hover(move |s| s.bg(hover_bg))
                            .on_press(move || {
                                bg_cx.dispatch(UiIntent::OpenRightRoute(RightPanelRoute::Session(
                                    SessionSubTab::Background,
                                )));
                            })
                            .child(
                                text("查看后台 ↗")
                                    .text_size(px(ui_px))
                                    .text_color(theme.brand),
                            ),
                        theme,
                    ))
                })
                .when(more, |el| {
                    el.child(with_neutral_focus(
                        view()
                            .test_id(&format!("load-tool-{}", record.id))
                            .cursor_pointer()
                            .px(px(6.))
                            .py(px(2.))
                            .rounded(theme.r_chip)
                            .hover(move |s| s.bg(hover_bg))
                            .on_press(move || {
                                dom_more.set_tool_output_budget(&key_more, next_end);
                            })
                            .child(
                                text("继续加载")
                                    .text_size(px(ui_px))
                                    .text_color(theme.brand),
                            ),
                        theme,
                    ))
                })
                .child(with_neutral_focus(
                    view()
                        .test_id(&format!("copy-tool-{}", record.id))
                        .cursor_pointer()
                        .px(px(6.))
                        .py(px(2.))
                        .rounded(theme.r_chip)
                        .hover(move |s| s.bg(hover_bg))
                        .on_press(move || {
                            copy_text_with_toast(
                                &copy_store,
                                &copy_key,
                                &copy_text,
                                "已复制工具输出",
                            );
                        })
                        .child(
                            text(if more {
                                "复制已展示内容"
                            } else {
                                "复制输出"
                            })
                            .text_size(px(ui_px))
                            .text_color(theme.text_muted),
                        ),
                    theme,
                )),
        )
        .into_element()
}

#[allow(clippy::too_many_arguments)]
fn compact_rail_summary_row(
    theme: &NshTheme,
    id: &str,
    icon: CardIcon,
    status: SummaryStatus,
    quiet: bool,
    sentence: String,
    diff_stats: Option<(usize, usize)>,
    duration: Option<String>,
    failure: Option<&(String, String)>,
    search_hit: bool,
    on_toggle: Rc<dyn Fn()>,
) -> AnyElement {
    let ui_px = card_ui_font_px(theme);
    let ui_lh = theme.typo.ui_line_height.max(ui_px + 5.0);
    let mono = theme.fonts.mono_stack.clone();
    let severity = status.severity();
    let (icon_kind, icon_color) = status.icon(theme, icon, quiet);
    let icon_el = render_card_svg(icon_kind, 14.0, icon_color);
    let hover_bg = theme.hover;
    let active_bg = theme.active;

    with_neutral_focus(
        view()
            .test_id(id)
            .w_full()
            .rounded(theme.r_control)
            .when(search_hit, |el| {
                el.rounded(theme.r_shell)
                    .border_1()
                    .border_color(theme.search_match_border())
                    .py(px(1.))
            })
            .cursor_pointer()
            .hover(move |s| s.bg(hover_bg))
            .active(move |s| s.bg(active_bg))
            .on_press(move || on_toggle())
            .flex()
            .flex_row()
            .items_stretch()
            .child(render_card_rail_gutter(
                icon_el,
                false,
                false,
                card_rail_line_color(severity, theme),
            ))
            .child(
                view()
                    .flex_1()
                    .min_w(px(0.))
                    .min_h(px(CARD_RAIL_ROW_MIN_HEIGHT))
                    .pr(px(6.))
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(8.))
                    .child(
                        text(SharedString::from(sentence))
                            .flex_1()
                            .min_w(px(0.))
                            .truncate()
                            .text_size(px(ui_px))
                            .line_height(px(ui_lh))
                            .text_color(if severity == CardRailSeverity::Error {
                                theme.text_muted
                            } else {
                                theme.text_faint
                            }),
                    )
                    .when_some(diff_stats, |row, (add, del)| {
                        row.child(render_muted_diff_stat_pair(theme, add, del))
                    })
                    .when_some(status.render_badge(theme, failure), |row, badge| {
                        row.child(badge)
                    })
                    .when_some(duration, |row, d| {
                        row.child(
                            text(SharedString::from(d))
                                .font_family(mono)
                                .text_size(px(ui_px))
                                .line_height(px(ui_lh))
                                .text_color(theme.text_faint)
                                .flex_shrink_0(),
                        )
                    })
                    .child(render_card_svg(
                        CardIcon::ChevronRight,
                        13.0,
                        theme.text_faint,
                    )),
            ),
        theme,
    )
    .into_element()
}

/// Renders an adjacent tool-call group card in the C+A rail style (`WO-005` / `WO-021`).
///
/// Wraps its body in a `dynamic` region subscribed to `CardDomainStore.rev` and `theme_mode`
/// so clicking nested child tool rows inside an expanded group immediately refreshes UI (`P2-10`).
#[allow(clippy::too_many_arguments)]
pub fn render_tool_call_group_card(
    cx: &FeatureCtx,
    _theme: &NshTheme,
    target: &CardTargetContext,
    group_key: &str,
    records: &[ToolCallRecord],
    turn_is_live: bool,
    waiting_user: bool,
    expanded: bool,
    search_target_item_id: Option<&str>,
    on_toggle_group: Rc<dyn Fn()>,
) -> AnyElement {
    let cx_dyn = cx.clone();
    let target_dyn = target.clone();
    let group_key_owned = group_key.to_owned();
    let records_owned = records.to_vec();
    let search_target_owned = search_target_item_id.map(str::to_owned);
    let domain = card_domain_store(&cx.store);

    dynamic(move || {
        let _ = domain.rev.get();
        let _ = cx_dyn.store.signals.theme_mode.get();
        let theme = current_theme();
        render_tool_call_group_card_inner(
            &cx_dyn,
            &theme,
            &target_dyn,
            &group_key_owned,
            &records_owned,
            turn_is_live,
            waiting_user,
            expanded,
            search_target_owned.as_deref(),
            Rc::clone(&on_toggle_group),
        )
    })
}

#[allow(clippy::too_many_arguments)]
fn render_tool_call_group_card_inner(
    cx: &FeatureCtx,
    theme: &NshTheme,
    target: &CardTargetContext,
    group_key: &str,
    records: &[ToolCallRecord],
    turn_is_live: bool,
    waiting_user: bool,
    expanded: bool,
    search_target_item_id: Option<&str>,
    on_toggle_group: Rc<dyn Fn()>,
) -> AnyElement {
    let effective_waiting = turn_is_live && waiting_user;
    if let [single] = records {
        let is_hit = search_target_item_id == Some(single.id.as_str());
        return render_tool_call_rail_item(
            cx,
            theme,
            target,
            single,
            None,
            is_hit,
            effective_waiting,
        );
    }

    let summary = summarize_tool_call_group(records);
    let status = summary.display_status_for_live(turn_is_live, effective_waiting);
    let severity = status.severity();
    let line_color = card_rail_line_color(severity, theme);
    let has_search_hit = search_target_item_id.is_some();
    let humorous = cx.store.preferences.get().humorous_process_copy;

    if !expanded {
        let failure = if turn_is_live {
            None
        } else {
            records
                .iter()
                .rev()
                .find_map(|r| failure_label(r).map(|label| (r.id.clone(), label)))
        };
        return compact_rail_summary_row(
            theme,
            &format!("tool-group-hdr-{group_key}"),
            CardIcon::Layers,
            status,
            false,
            format_collapsed_tool_group_sentence(
                group_key,
                records,
                &summary,
                turn_is_live,
                effective_waiting,
                humorous,
            ),
            summary.diff_stats,
            summary.total_duration_label,
            failure.as_ref(),
            has_search_hit,
            on_toggle_group,
        );
    }

    let ui_px = card_ui_font_px(theme);
    let ui_lh = theme.typo.ui_line_height.max(ui_px + 5.0);
    let hover_bg = theme.hover;
    let active_bg = theme.active;
    let show_bottom_collapse = records.len() >= 5;
    let total_count = records.len();
    let (hdr_icon, hdr_color) = status.icon(theme, CardIcon::Layers, false);
    let header_icon = render_card_svg(hdr_icon, 14.0, hdr_color);
    let toggle_top = Rc::clone(&on_toggle_group);
    let toggle_bottom = on_toggle_group;

    let child_rows: Vec<AnyElement> = records
        .iter()
        .enumerate()
        .map(|(pos, record)| {
            let is_last = pos + 1 == total_count;
            let connect_below = !is_last || show_bottom_collapse;
            let is_hit = search_target_item_id == Some(record.id.as_str());
            render_tool_call_rail_item(
                cx,
                theme,
                target,
                record,
                Some((true, connect_below, line_color)),
                is_hit,
                false,
            )
        })
        .collect();

    view()
        .test_id(&format!("tool-group-{group_key}"))
        .w_full()
        .flex()
        .flex_col()
        .gap(px(2.))
        .when(has_search_hit, |el| {
            el.rounded(theme.r_shell)
                .border_1()
                .border_color(theme.search_match_border())
                .py(px(2.))
        })
        .child(with_neutral_focus(
            view()
                .test_id(&format!("tool-group-hdr-{group_key}"))
                .w_full()
                .rounded(theme.r_control)
                .cursor_pointer()
                .hover(move |s| s.bg(hover_bg))
                .active(move |s| s.bg(active_bg))
                .on_press(move || toggle_top())
                .flex()
                .flex_row()
                .items_stretch()
                .child(render_card_rail_gutter(
                    header_icon,
                    false,
                    true,
                    line_color,
                ))
                .child(
                    view()
                        .flex_1()
                        .min_w(px(0.))
                        .min_h(px(CARD_RAIL_ROW_MIN_HEIGHT))
                        .pr(px(6.))
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(8.))
                        .child(
                            text(SharedString::from(format!("工具调用组 · {total_count} 项")))
                                .text_size(px(ui_px))
                                .line_height(px(ui_lh))
                                .text_color(theme.text_muted)
                                .flex_shrink_0(),
                        )
                        .when(!summary.category_breakdown.is_empty(), |row| {
                            row.child(
                                text(SharedString::from(summary.category_breakdown.clone()))
                                    .flex_1()
                                    .min_w(px(0.))
                                    .truncate()
                                    .text_size(px(ui_px))
                                    .line_height(px(ui_lh))
                                    .text_color(theme.text_faint),
                            )
                        })
                        .when(summary.category_breakdown.is_empty(), |row| {
                            row.child(view().flex_1().min_w(px(8.)))
                        })
                        .when_some(summary.diff_stats, |row, (add, del)| {
                            row.child(render_diff_stat_pair(theme, add, del))
                        })
                        .when_some(status.render_badge(theme, None), |row, badge| {
                            row.child(badge)
                        })
                        .when_some(summary.total_duration_label, |row, d| {
                            row.child(
                                text(SharedString::from(d))
                                    .text_size(px(ui_px))
                                    .line_height(px(ui_lh))
                                    .text_color(theme.text_faint)
                                    .flex_shrink_0(),
                            )
                        })
                        .child(render_card_svg(
                            CardIcon::ChevronDown,
                            14.0,
                            theme.text_faint,
                        )),
                ),
            theme,
        ))
        .children(child_rows)
        .when(show_bottom_collapse, |container| {
            let collapse_icon = render_card_svg(CardIcon::ChevronUp, 14.0, theme.text_faint);
            container.child(with_neutral_focus(
                view()
                    .test_id(&format!("tool-group-ftr-{group_key}"))
                    .w_full()
                    .rounded(theme.r_control)
                    .cursor_pointer()
                    .hover(move |s| s.bg(hover_bg))
                    .active(move |s| s.bg(active_bg))
                    .on_press(move || toggle_bottom())
                    .flex()
                    .flex_row()
                    .items_stretch()
                    .child(render_card_rail_gutter(
                        collapse_icon,
                        true,
                        false,
                        line_color,
                    ))
                    .child(
                        view()
                            .flex_1()
                            .min_w(px(0.))
                            .min_h(px(CARD_RAIL_ROW_MIN_HEIGHT))
                            .pr(px(6.))
                            .flex()
                            .flex_row()
                            .items_center()
                            .child(
                                text(SharedString::from(format!(
                                    "收起以上 {total_count} 项工具调用"
                                )))
                                .text_size(px(ui_px))
                                .line_height(px(ui_lh))
                                .text_color(theme.text_faint),
                            ),
                    ),
                theme,
            ))
        })
        .into_element()
}

/// Renders the folded turn thinking & execution process block in the C+A rail style (`WO-006`).
#[allow(clippy::too_many_arguments)]
pub fn render_turn_process_card(
    cx: &FeatureCtx,
    theme: &NshTheme,
    turn_key: &str,
    summary: &TurnProcessSummary,
    turn_is_live: bool,
    waiting_user: bool,
    expanded: bool,
    has_search_hit: bool,
    expanded_children: Vec<AnyElement>,
    on_toggle_turn: Rc<dyn Fn()>,
) -> AnyElement {
    let status = summary.display_status_for_live_with_waiting(turn_is_live, waiting_user);
    let line_color = card_rail_line_color(status.severity(), theme);
    let humorous = cx.store.preferences.get().humorous_process_copy;

    let collapsed_failure = if turn_is_live {
        None
    } else {
        summary.failure.as_ref()
    };

    if !expanded {
        return compact_rail_summary_row(
            theme,
            &format!("turn-process-hdr-{turn_key}"),
            CardIcon::Sparkles,
            status,
            false,
            format_collapsed_turn_process_sentence(
                turn_key,
                summary,
                turn_is_live,
                waiting_user,
                humorous,
            ),
            summary.diff_stats,
            summary.total_duration_label.clone(),
            collapsed_failure,
            has_search_hit,
            on_toggle_turn,
        );
    }

    let ui_px = card_ui_font_px(theme);
    let ui_lh = theme.typo.ui_line_height.max(ui_px + 5.0);
    let mono = theme.fonts.mono_stack.clone();
    let hover_bg = theme.hover;
    let active_bg = theme.active;
    let (hdr_icon, hdr_color) = status.icon(theme, CardIcon::Sparkles, false);
    let header_icon = render_card_svg(hdr_icon, 14.0, hdr_color);
    let toggle_top = Rc::clone(&on_toggle_turn);
    let toggle_bottom = on_toggle_turn;
    let total_steps = summary.total_steps;

    let header_row = with_neutral_focus(
        view()
            .test_id(&format!("turn-process-hdr-{turn_key}"))
            .w_full()
            .rounded(theme.r_control)
            .cursor_pointer()
            .hover(move |s| s.bg(hover_bg))
            .active(move |s| s.bg(active_bg))
            .on_press(move || toggle_top())
            .flex()
            .flex_row()
            .items_stretch()
            .child(render_card_rail_gutter(
                header_icon,
                false,
                true,
                line_color,
            ))
            .child(
                view()
                    .flex_1()
                    .min_w(px(0.))
                    .min_h(px(CARD_RAIL_ROW_MIN_HEIGHT))
                    .pr(px(6.))
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(8.))
                    .child(
                        text(SharedString::from(if summary.breakdown.is_empty() {
                            "思考与执行过程".to_string()
                        } else {
                            summary.breakdown.clone()
                        }))
                        .flex_1()
                        .min_w(px(0.))
                        .truncate()
                        .text_size(px(ui_px))
                        .line_height(px(ui_lh))
                        .text_color(theme.text_muted),
                    )
                    .when_some(
                        status.render_badge(theme, summary.failure.as_ref()),
                        |row, badge| row.child(badge),
                    )
                    .when_some(summary.diff_stats, |row, (add, del)| {
                        row.child(render_muted_diff_stat_pair(theme, add, del))
                    })
                    .when_some(summary.total_duration_label.clone(), |row, d| {
                        row.child(
                            text(SharedString::from(d))
                                .font_family(mono)
                                .text_size(px(ui_px))
                                .line_height(px(ui_lh))
                                .text_color(theme.text_faint)
                                .flex_shrink_0(),
                        )
                    })
                    .child(
                        text("收起")
                            .text_size(px(ui_px))
                            .line_height(px(ui_lh))
                            .text_color(theme.text_faint)
                            .flex_shrink_0(),
                    )
                    .child(render_card_svg(
                        CardIcon::ChevronDown,
                        13.0,
                        theme.text_faint,
                    )),
            ),
        theme,
    );

    let footer_icon = render_card_svg(CardIcon::ChevronUp, 14.0, theme.text_faint);
    view()
        .test_id(&format!("turn-process-{turn_key}"))
        .w_full()
        .flex()
        .flex_col()
        .gap(px(2.))
        .when(has_search_hit, |el| {
            el.rounded(theme.r_shell)
                .border_1()
                .border_color(theme.search_match_border())
                .py(px(2.))
        })
        .child(header_row)
        .child(
            view()
                .w_full()
                .flex()
                .flex_row()
                .items_stretch()
                .child(render_card_rail_stem(line_color, true, true))
                .child(
                    view()
                        .flex_1()
                        .min_w(px(0.))
                        .py(px(2.))
                        .flex()
                        .flex_col()
                        .gap(px(6.))
                        .children(expanded_children),
                ),
        )
        .child(with_neutral_focus(
            view()
                .test_id(&format!("turn-process-ftr-{turn_key}"))
                .w_full()
                .rounded(theme.r_control)
                .cursor_pointer()
                .hover(move |s| s.bg(hover_bg))
                .active(move |s| s.bg(active_bg))
                .on_press(move || toggle_bottom())
                .flex()
                .flex_row()
                .items_stretch()
                .child(render_card_rail_gutter(
                    footer_icon,
                    true,
                    false,
                    line_color,
                ))
                .child(
                    view()
                        .flex_1()
                        .min_w(px(0.))
                        .min_h(px(CARD_RAIL_ROW_MIN_HEIGHT))
                        .pr(px(6.))
                        .flex()
                        .flex_row()
                        .items_center()
                        .child(
                            text(SharedString::from(format!(
                                "收起思考与执行过程（共 {total_steps} 项）"
                            )))
                            .text_size(px(ui_px))
                            .line_height(px(ui_lh))
                            .text_color(theme.text_faint),
                        ),
                ),
            theme,
        ))
        .into_element()
}
