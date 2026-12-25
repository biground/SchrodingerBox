//! Conversation-stream cross-engine handoff UI components (`WO-154`):
//! - Contract C: Clean `A → B 接力 · 详情 ▾` divider capsule + expandable read-only audit drawer
//!   (strictly ZERO extra episode header rows, ZERO exposed internal thread IDs, ZERO `⟦SB1⟧` tags).
//! - Contract B: Stream-tail `RateLimitNoticeCard` with one-click backup retry/continue, honest
//!   no-auto-rollback callout on partial turns, VerifyOnly guard on contradictory terminals, and
//!   an engine-only backup dropdown (ZERO duplicate model/thinking chips — links directly to the
//!   bottom Composer native searchable model & thinking selectors).
//! - Typography redline: ALL readable text strictly `>= 15px`, tabular numerals on metrics/timers.

use gpui::{
    AnyElement, InteractiveElement, IntoElement, MouseButton, ParentElement, SharedString,
    StatefulInteractiveElement, Styled, WeakEntity, div, prelude::FluentBuilder as _, px, svg,
};
use gpui_kit_assets::IconName;
use workbench_core::model::{
    HandoffChainSnapshot, HandoffMode, HarnessDefaultConfig, HarnessKind, ModelOption,
    RateLimitActionMode, RateLimitNoticeState, ThinkingLevel, ThreadHandoffEdge,
    display_harness_name, short_harness_badge, strip_sb1_markers,
};

use crate::layout::WorkbenchShell;
use crate::sidebar::render_engine_badge;
use crate::theme::GpuiTheme;

/// Minimum readable UI text size enforced across all WO-154 handoff surfaces (15px redline).
pub const HANDOFF_MIN_FONT_PX: f32 = 15.0;

/// Pure, GPUI-free projection of a single [`ThreadHandoffEdge`] rendered as a centered divider
/// capsule in the conversation stream (strictly free of internal thread IDs).
#[derive(Debug, Clone, PartialEq)]
#[allow(dead_code)]
pub struct HandoffDividerProjection {
    pub edge_id: String,
    pub from_harness: HarnessKind,
    pub to_harness: HarnessKind,
    pub action_label: String,
    pub short_summary: String,
    pub trigger_badge: &'static str,
    pub target_spec: String,
    pub context_tier_label: String,
    pub drift_summary: Option<String>,
    pub carried_preview: Option<String>,
    pub min_font_px: f32,
}

fn format_carried_kib(bytes: usize) -> String {
    if bytes == 0 {
        "0 KiB".to_string()
    } else if bytes < 1024 {
        format!("{bytes} B")
    } else {
        format!("{:.1} KiB", (bytes as f64) / 1024.0)
    }
}

/// Projects a persisted [`ThreadHandoffEdge`] into the concise divider capsule & read-only audit
/// drawer view model without exposing internal physical thread IDs or `⟦SB1⟧` tokens.
pub fn build_handoff_divider_projection(edge: &ThreadHandoffEdge) -> HandoffDividerProjection {
    let to_name = short_harness_badge(edge.to_harness);
    let action_label = match edge.handoff_mode {
        HandoffMode::ResumeExisting => format!("恢复原 {to_name} 会话"),
        HandoffMode::FreshThread => format!("{to_name} 接力"),
    };

    let kib = format_carried_kib(edge.carried_bytes);
    let short_summary = if edge.omitted_turns > 0 {
        format!("已同步 {kib} · 折叠 {} 轮", edge.omitted_turns)
    } else if edge.carried_bytes > 0 {
        format!("已同步 {kib}")
    } else {
        edge.trigger_kind.badge_label().to_string()
    };

    let model_part = edge
        .to_model_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("默认模型");
    let thinking_part = edge
        .to_thinking_level
        .map(|t| format!(" · 思考 {}", t.label()))
        .unwrap_or_default();
    let target_spec = format!(
        "{} · {model_part}{thinking_part}",
        display_harness_name(edge.to_harness)
    );

    let context_tier_label = if edge.omitted_turns > 0 {
        format!(
            "智能折叠摘要 ({kib} / 折叠中间 {} 轮)",
            edge.omitted_turns
        )
    } else if edge.handoff_mode == HandoffMode::ResumeExisting {
        format!("离开期增量直传 ({kib} / 原会话续聊)")
    } else {
        format!("完整增量直传 ({kib} / 0 轮折叠)")
    };

    let carried_preview = edge
        .carried_preview
        .as_deref()
        .map(strip_sb1_markers)
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());

    HandoffDividerProjection {
        edge_id: edge.id.clone(),
        from_harness: edge.from_harness,
        to_harness: edge.to_harness,
        action_label,
        short_summary,
        trigger_badge: edge.trigger_kind.badge_label(),
        target_spec,
        context_tier_label,
        drift_summary: edge
            .drift_summary
            .as_deref()
            .map(strip_sb1_markers)
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty()),
        carried_preview,
        min_font_px: HANDOFF_MIN_FONT_PX,
    }
}

/// Engine-only backup candidate displayed inside the stream-tail `RateLimitNoticeCard` dropdown.
/// Deliberately carries ONLY the target engine + its default config preview (never nested
/// model/thinking chip lists).
#[derive(Debug, Clone, PartialEq, Eq)]
#[allow(dead_code)]
pub struct RateLimitBackupCandidate {
    pub harness: HarnessKind,
    pub default_model_id: Option<String>,
    pub default_model_label: String,
    pub default_thinking: ThinkingLevel,
    pub handoff_mode: HandoffMode,
    pub quota_badge: Option<String>,
    pub blocked_reason: Option<String>,
}

/// Pure, GPUI-free projection of the stream-tail [`RateLimitNoticeState`] card.
#[derive(Debug, Clone, PartialEq)]
#[allow(dead_code)]
pub struct RateLimitCardProjection {
    pub thread_id: String,
    pub limited_harness: HarnessKind,
    pub title: String,
    pub kind_badge: String,
    pub is_partial_or_verify: bool,
    pub countdown_label: Option<String>,
    pub diagnostic: String,
    pub honest_note: Option<String>,
    pub primary_backup: Option<RateLimitBackupCandidate>,
    pub primary_button_label: Option<String>,
    pub alternative_engines: Vec<RateLimitBackupCandidate>,
    pub min_font_px: f32,
}

/// Formats remaining time until `resets_at_ms` as `MM:SS` or `Xh Ym` for tabular-nums display.
pub fn format_handoff_countdown_label(resets_at_ms: i64, now_ms: i64) -> Option<String> {
    let rem_ms = resets_at_ms.saturating_sub(now_ms);
    if rem_ms <= 0 {
        return Some("即将恢复".to_string());
    }
    let total_secs = (rem_ms / 1000) as u64;
    if total_secs < 3600 {
        let m = total_secs / 60;
        let s = total_secs % 60;
        Some(format!("{m:02}:{s:02}"))
    } else {
        let h = total_secs / 3600;
        let m = (total_secs % 3600) / 60;
        Some(format!("{h}h {m:02}m"))
    }
}

/// Resolves the backup candidate list (ordered by priority, strictly excluding the limited harness)
/// and projects the complete [`RateLimitCardProjection`].
pub fn build_rate_limit_card_projection(
    notice: &RateLimitNoticeState,
    chain: Option<&HandoffChainSnapshot>,
    available_models: &[ModelOption],
    harness_defaults: &std::collections::BTreeMap<HarnessKind, HarnessDefaultConfig>,
    now_ms: i64,
) -> RateLimitCardProjection {
    let backup_order: [HarnessKind; 2] = match notice.limited_harness {
        HarnessKind::Codex => [HarnessKind::Pi, HarnessKind::Agy],
        HarnessKind::Pi => [HarnessKind::Codex, HarnessKind::Agy],
        HarnessKind::Agy => [HarnessKind::Codex, HarnessKind::Pi],
    };

    let alternatives: Vec<RateLimitBackupCandidate> = backup_order
        .into_iter()
        .map(|harness| {
            let cfg = harness_defaults.get(&harness);
            let default_model_id = cfg.and_then(|c| c.model_id.clone()).or_else(|| {
                available_models
                    .iter()
                    .find(|m| m.harness == harness)
                    .map(|m| m.id.clone())
            });
            let resolved_model_opt = default_model_id.as_deref().and_then(|mid| {
                available_models
                    .iter()
                    .find(|m| m.harness == harness && m.id == mid)
            });
            let default_model_label = resolved_model_opt
                .map(|m| m.label.clone())
                .or_else(|| default_model_id.clone())
                .unwrap_or_else(|| format!("{} 默认", short_harness_badge(harness)));
            let default_thinking = cfg
                .and_then(|c| c.thinking_level)
                .unwrap_or(ThinkingLevel::High);
            // P2-3: Respect existing resumable segment on this chain when no file drift occurred.
            let can_resume_earlier = chain
                .and_then(|c| c.earlier_segment_for(harness))
                .is_some_and(|seg| seg.has_native_session)
                && notice.partial_changed_files.is_empty();
            let handoff_mode = if can_resume_earlier {
                HandoffMode::ResumeExisting
            } else {
                HandoffMode::FreshThread
            };
            // P2-4: Guard image-carrying source turns when default model is known text-only.
            let blocked_reason = if notice.source_has_images
                && resolved_model_opt.is_some_and(|m| m.supports_image == Some(false))
            {
                Some("含图片消息，请改选支持视觉的模型".to_string())
            } else {
                None
            };
            RateLimitBackupCandidate {
                harness,
                default_model_id,
                default_model_label,
                default_thinking,
                handoff_mode,
                quota_badge: None,
                blocked_reason,
            }
        })
        .collect();

    let primary_backup = alternatives
        .iter()
        .find(|c| c.blocked_reason.is_none())
        .or_else(|| alternatives.first())
        .cloned();
    let is_partial_or_verify = !matches!(notice.action_mode, RateLimitActionMode::ReplayCleanTurn { .. });

    let kind_badge = match &notice.action_mode {
        RateLimitActionMode::ReplayCleanTurn { .. } => {
            format!("{} · 零副作用", notice.kind.badge_label())
        }
        RateLimitActionMode::ContinueFromPartial => {
            if notice.partial_changed_files.is_empty() {
                "半途中断 · 保留进度".to_string()
            } else {
                format!("半途中断 · 已改 {} 文件", notice.partial_changed_files.len())
            }
        }
        RateLimitActionMode::VerifyOnly => "状态待核对".to_string(),
    };

    let honest_note = match &notice.action_mode {
        RateLimitActionMode::ReplayCleanTurn { .. } => None,
        RateLimitActionMode::ContinueFromPartial => {
            let files_part = if notice.partial_changed_files.is_empty() {
                "上方已产生的输出与文件状态将原样保留".to_string()
            } else {
                format!(
                    "已改动文件（{}）将原样保留",
                    notice
                        .partial_changed_files
                        .iter()
                        .take(3)
                        .cloned()
                        .collect::<Vec<_>>()
                        .join("、")
                )
            };
            Some(format!(
                "{files_part}，系统绝不自动回滚工作区；备用引擎将先核对磁盘现状再继续剩余步骤。"
            ))
        }
        RateLimitActionMode::VerifyOnly => Some(
            "检测到限流报错后又收到完成终态，为防重复执行已隐藏一键重发；请先核对上方输出再按需切换引擎。"
                .to_string(),
        ),
    };

    let primary_button_label = match (&notice.action_mode, &primary_backup) {
        (RateLimitActionMode::ReplayCleanTurn { .. }, Some(backup))
            if backup.blocked_reason.is_none() =>
        {
            let verb = if backup.handoff_mode == HandoffMode::ResumeExisting {
                "恢复重试"
            } else {
                "重试"
            };
            Some(format!("用 {} {verb}", short_harness_badge(backup.harness)))
        }
        (RateLimitActionMode::ContinueFromPartial, Some(backup))
            if backup.blocked_reason.is_none() =>
        {
            let verb = if backup.handoff_mode == HandoffMode::ResumeExisting {
                "恢复继续"
            } else {
                "接力继续"
            };
            Some(format!("用 {} {verb}", short_harness_badge(backup.harness)))
        }
        _ => None,
    };

    let countdown_label = notice
        .resets_at_ms
        .and_then(|ts| format_handoff_countdown_label(ts, now_ms));

    RateLimitCardProjection {
        thread_id: notice.thread_id.clone(),
        limited_harness: notice.limited_harness,
        title: notice.title.clone(),
        kind_badge,
        is_partial_or_verify,
        countdown_label,
        diagnostic: notice.diagnostic_summary.clone(),
        honest_note,
        primary_backup,
        primary_button_label,
        alternative_engines: alternatives,
        min_font_px: HANDOFF_MIN_FONT_PX,
    }
}

/// Renders the clean centered `A → B 接力 · 详情 ▾` divider capsule and optional read-only audit
/// drawer directly inside the conversation reading lane (`>= 15px` typography, zero episode header).
pub(crate) fn render_handoff_divider_card(
    theme: &GpuiTheme,
    edge: &ThreadHandoffEdge,
    expanded: bool,
    shell: WeakEntity<WorkbenchShell>,
) -> AnyElement {
    let proj = build_handoff_divider_projection(edge);
    let edge_id_toggle = proj.edge_id.clone();
    let edge_id_jump = proj.edge_id.clone();
    let shell_toggle = shell.clone();
    let shell_jump = shell;
    let from_name = short_harness_badge(proj.from_harness);
    let font_px = theme.typo.ui_sm_size.max(HANDOFF_MIN_FONT_PX);

    div()
        .id(SharedString::from(format!("handoff-divider-{}", proj.edge_id)))
        .w_full()
        .my(px(6.))
        .flex()
        .flex_col()
        .gap(px(8.))
        .child(
            div()
                .w_full()
                .flex()
                .flex_row()
                .items_center()
                .gap(px(12.))
                .child(div().flex_1().h(px(1.)).bg(theme.line_strong))
                .child(
                    div()
                        .id(SharedString::from(format!(
                            "btn-handoff-divider-toggle-{}",
                            proj.edge_id
                        )))
                        .min_h(px(36.))
                        .px(px(12.))
                        .py(px(4.))
                        .rounded(px(8.))
                        .bg(theme.raised)
                        .border_1()
                        .border_color(if expanded {
                            theme.brand
                        } else {
                            theme.line_strong
                        })
                        .shadow(theme.sh_xs.clone())
                        .cursor_pointer()
                        .hover(|s| s.bg(theme.hover))
                        .active(|s| s.bg(theme.active))
                        .on_click(move |_, _, cx| {
                            let id = edge_id_toggle.clone();
                            let _ = shell_toggle.update(cx, |this, cx| {
                                this.toggle_handoff_divider_expanded(id, cx);
                            });
                        })
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(7.))
                        .text_size(px(font_px))
                        .font_features(theme.tabular_nums())
                        .child(render_engine_badge(theme, proj.from_harness))
                        .child(
                            div()
                                .font_weight(gpui::FontWeight::SEMIBOLD)
                                .text_color(theme.text)
                                .child(from_name),
                        )
                        .child(
                            svg()
                                .path(IconName::ArrowRight.path())
                                .size(px(14.))
                                .text_color(theme.text_faint),
                        )
                        .child(render_engine_badge(theme, proj.to_harness))
                        .child(
                            div()
                                .font_weight(gpui::FontWeight::SEMIBOLD)
                                .text_color(theme.text)
                                .child(proj.action_label.clone()),
                        )
                        .child(div().text_color(theme.text_ghost).child("·"))
                        .child(
                            div()
                                .text_color(theme.accent_ink)
                                .font_weight(gpui::FontWeight::MEDIUM)
                                .flex()
                                .flex_row()
                                .items_center()
                                .gap(px(3.))
                                .child("详情")
                                .child(
                                    svg()
                                        .path(if expanded {
                                            IconName::ChevronUp.path()
                                        } else {
                                            IconName::ChevronDown.path()
                                        })
                                        .size(px(14.))
                                        .text_color(theme.accent_ink),
                                ),
                        ),
                )
                .child(div().flex_1().h(px(1.)).bg(theme.line_strong)),
        )
        .when(expanded, |col| {
            col.child(
                div()
                    .id(SharedString::from(format!(
                        "handoff-divider-drawer-{}",
                        proj.edge_id
                    )))
                    .w_full()
                    .p(px(14.))
                    .rounded(px(10.))
                    .bg(theme.inset)
                    .border_1()
                    .border_color(theme.line_strong)
                    .flex()
                    .flex_col()
                    .gap(px(10.))
                    .text_size(px(font_px))
                    .font_features(theme.tabular_nums())
                    .child(
                        div()
                            .w_full()
                            .flex()
                            .flex_wrap()
                            .gap(px(8.))
                            .child(render_audit_kv(theme, "触发来源", proj.trigger_badge, font_px))
                            .child(render_audit_kv(theme, "目标配置", &proj.target_spec, font_px))
                            .child(render_audit_kv(
                                theme,
                                "上下文承载",
                                &proj.context_tier_label,
                                font_px,
                            )),
                    )
                    .when_some(proj.drift_summary.clone(), |drawer, drift| {
                        drawer.child(
                            div()
                                .w_full()
                                .px(px(12.))
                                .py(px(9.))
                                .rounded(px(8.))
                                .bg(theme.caution.opacity(0.11))
                                .border_1()
                                .border_color(theme.caution.opacity(0.32))
                                .flex()
                                .flex_row()
                                .items_start()
                                .gap(px(8.))
                                .child(
                                    svg()
                                        .path(IconName::CircleAlert.path())
                                        .size(px(16.))
                                        .mt(px(2.))
                                        .flex_shrink_0()
                                        .text_color(theme.caution),
                                )
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w(px(0.))
                                        .text_color(theme.text)
                                        .child(drift),
                                ),
                        )
                    })
                    .when_some(proj.carried_preview.clone(), |drawer, preview| {
                        drawer.child(
                            div()
                                .w_full()
                                .px(px(12.))
                                .py(px(10.))
                                .rounded(px(8.))
                                .bg(theme.panel)
                                .border_1()
                                .border_color(theme.line)
                                .flex()
                                .flex_col()
                                .gap(px(6.))
                                .child(
                                    div()
                                        .text_color(theme.text_faint)
                                        .font_weight(gpui::FontWeight::MEDIUM)
                                        .child("交接摘要预览（只读 · 仅瞬态注入）"),
                                )
                                .child(
                                    div()
                                        .text_color(theme.text_muted)
                                        .child(preview),
                                ),
                        )
                    })
                    .child(
                        div()
                            .w_full()
                            .pt(px(6.))
                            .border_t_1()
                            .border_color(theme.line)
                            .flex()
                            .flex_row()
                            .items_center()
                            .justify_between()
                            .gap(px(8.))
                            .child(
                                div()
                                    .text_color(theme.text_faint)
                                    .child("Worktree 绑定与子会话监听已随事务继承"),
                            )
                            .child(
                                div()
                                    .id(SharedString::from(format!(
                                        "btn-handoff-jump-prev-{}",
                                        proj.edge_id
                                    )))
                                    .h(px(32.))
                                    .px(px(10.))
                                    .rounded(px(6.))
                                    .bg(theme.panel)
                                    .border_1()
                                    .border_color(theme.line_strong)
                                    .cursor_pointer()
                                    .hover(|s| s.bg(theme.hover))
                                    .active(|s| s.bg(theme.active))
                                    .on_click(move |_, _, cx| {
                                        let id = edge_id_jump.clone();
                                        let _ = shell_jump.update(cx, |this, cx| {
                                            this.jump_to_previous_handoff_episode(&id, cx);
                                        });
                                    })
                                    .flex()
                                    .flex_row()
                                    .items_center()
                                    .gap(px(5.))
                                    .text_color(theme.text)
                                    .child(
                                        svg()
                                            .path(IconName::ArrowUp.path())
                                            .size(px(14.))
                                            .text_color(theme.text_muted),
                                    )
                                    .child(format!("上一段（{from_name}）")),
                            ),
                    ),
            )
        })
        .into_any_element()
}

fn render_audit_kv(
    theme: &GpuiTheme,
    key: &str,
    value: &str,
    font_px: f32,
) -> impl IntoElement {
    div()
        .flex_1()
        .min_w(px(180.))
        .px(px(10.))
        .py(px(8.))
        .rounded(px(6.))
        .bg(theme.panel)
        .border_1()
        .border_color(theme.line)
        .flex()
        .flex_col()
        .gap(px(2.))
        .child(
            div()
                .text_size(px(font_px))
                .text_color(theme.text_faint)
                .child(key.to_string()),
        )
        .child(
            div()
                .text_size(px(font_px))
                .font_weight(gpui::FontWeight::MEDIUM)
                .text_color(theme.text)
                .child(value.to_string()),
        )
}

/// Renders the stream-tail `RateLimitNoticeCard` (Entry A).
///
/// Strict UI discipline:
/// - Secondary "切换其他引擎 ▾" picker lists ONLY target engines (NO nested model/thinking chips);
///   picking an engine stages it with its default config and highlights the bottom Composer native
///   searchable model dropdown & thinking selector.
/// - Every readable text node strictly `>= 15px`.
#[allow(clippy::too_many_arguments)]
pub(crate) fn render_rate_limit_notice_card(
    theme: &GpuiTheme,
    proj: &RateLimitCardProjection,
    dropdown_open: bool,
    dispatching: bool,
    shell: WeakEntity<WorkbenchShell>,
) -> AnyElement {
    let font_px = theme.typo.ui_sm_size.max(HANDOFF_MIN_FONT_PX);
    let title_px = (font_px + 1.5).max(16.5);
    let accent_color = if proj.is_partial_or_verify {
        theme.caution
    } else {
        theme.bad
    };
    let source_tid = proj.thread_id.clone();

    div()
        .id("rate-limit-notice-card")
        .relative()
        .w_full()
        .rounded(px(12.))
        .bg(theme.raised)
        .border_1()
        .border_color(theme.line_strong)
        .shadow(theme.sh_xs.clone())
        .pl(px(20.))
        .pr(px(16.))
        .py(px(14.))
        .flex()
        .flex_col()
        .gap(px(10.))
        .text_size(px(font_px))
        .font_features(theme.tabular_nums())
        // Left 3px architectural status stripe
        .child(
            div()
                .absolute()
                .left_0()
                .top(px(12.))
                .bottom(px(12.))
                .w(px(3.))
                .rounded_r(px(2.))
                .bg(accent_color),
        )
        // Header row: engine icon + title + kind badge + optional countdown
        .child(
            div()
                .w_full()
                .flex()
                .flex_row()
                .items_center()
                .justify_between()
                .flex_wrap()
                .gap(px(8.))
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(8.))
                        .child(render_engine_badge(theme, proj.limited_harness))
                        .child(
                            div()
                                .text_size(px(title_px))
                                .font_weight(gpui::FontWeight::SEMIBOLD)
                                .text_color(theme.text)
                                .child(proj.title.clone()),
                        )
                        .child(
                            div()
                                .px(px(8.))
                                .py(px(2.))
                                .rounded(px(4.))
                                .bg(accent_color.opacity(0.11))
                                .border_1()
                                .border_color(accent_color.opacity(0.32))
                                .text_color(accent_color)
                                .font_weight(gpui::FontWeight::MEDIUM)
                                .child(proj.kind_badge.clone()),
                        ),
                )
                .when_some(proj.countdown_label.clone(), |head, cd| {
                    head.child(
                        div()
                            .px(px(10.))
                            .py(px(3.))
                            .rounded(px(6.))
                            .bg(theme.inset)
                            .border_1()
                            .border_color(theme.line)
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap(px(6.))
                            .text_color(theme.text_muted)
                            .child(
                                svg()
                                    .path(IconName::Clock.path())
                                    .size(px(14.))
                                    .text_color(theme.text_faint),
                            )
                            .child(format!("重置 {cd}")),
                    )
                }),
        )
        // Single-line cleaned diagnostic
        .child(
            div()
                .w_full()
                .text_color(theme.text_muted)
                .child(proj.diagnostic.clone()),
        )
        // Honest partial-turn / verify-only notice
        .when_some(proj.honest_note.clone(), |card, note| {
            card.child(
                div()
                    .w_full()
                    .px(px(12.))
                    .py(px(9.))
                    .rounded(px(8.))
                    .bg(theme.inset)
                    .border_1()
                    .border_color(theme.caution.opacity(0.32))
                    .flex()
                    .flex_row()
                    .items_start()
                    .gap(px(8.))
                    .child(
                        svg()
                            .path(IconName::Info.path())
                            .size(px(16.))
                            .mt(px(2.))
                            .flex_shrink_0()
                            .text_color(theme.caution),
                    )
                    .child(div().flex_1().min_w(px(0.)).text_color(theme.text).child(note)),
            )
        })
        // Action buttons row
        .child(
            div()
                .w_full()
                .flex()
                .flex_row()
                .items_center()
                .justify_between()
                .flex_wrap()
                .gap(px(8.))
                .child(
                    div()
                        .relative()
                        .flex()
                        .flex_row()
                        .items_center()
                        .flex_wrap()
                        .gap(px(8.))
                        .when_some(
                            proj.primary_button_label
                                .clone()
                                .zip(proj.primary_backup.clone()),
                            |row, (label, backup)| {
                                let tid = source_tid.clone();
                                let sh = shell.clone();
                                let backup_h = backup.harness;
                                let backup_model = backup.default_model_id.clone();
                                let backup_th = backup.default_thinking;
                                let backup_mode = backup.handoff_mode;
                                row.child(
                                    div()
                                        .id("btn-rate-limit-primary-handoff")
                                        .h(px(36.))
                                        .px(px(14.))
                                        .rounded(px(8.))
                                        .bg(theme.brand)
                                        .text_color(theme.brand_fg)
                                        .font_weight(gpui::FontWeight::SEMIBOLD)
                                        .shadow(theme.sh_xs.clone())
                                        .when(!dispatching, |btn| {
                                            btn.cursor_pointer()
                                                .hover(|s| s.bg(theme.brand_hover))
                                                .active(|s| s.bg(theme.brand_press))
                                                .on_click(move |_, _, cx| {
                                                    let t = tid.clone();
                                                    let m = backup_model.clone();
                                                    let _ = sh.update(cx, |this, cx| {
                                                        this.commit_rate_limit_handoff(
                                                            t,
                                                            backup_h,
                                                            m,
                                                            Some(backup_th),
                                                            backup_mode,
                                                            cx,
                                                        );
                                                    });
                                                })
                                        })
                                        .when(dispatching, |btn| btn.opacity(0.6))
                                        .flex()
                                        .flex_row()
                                        .items_center()
                                        .gap(px(7.))
                                        .child(
                                            svg()
                                                .path(if proj.is_partial_or_verify {
                                                    IconName::ArrowRight.path()
                                                } else {
                                                    IconName::RefreshCw.path()
                                                })
                                                .size(px(15.))
                                                .text_color(theme.brand_fg),
                                        )
                                        .child(if dispatching {
                                            "接力中…".to_string()
                                        } else {
                                            label
                                        }),
                                )
                            },
                        )
                        .child({
                            let sh = shell.clone();
                            div()
                                .id("btn-rate-limit-other-engine")
                                .h(px(36.))
                                .px(px(12.))
                                .rounded(px(8.))
                                .bg(theme.panel)
                                .border_1()
                                .border_color(if dropdown_open {
                                    theme.brand
                                } else {
                                    theme.line_strong
                                })
                                .text_color(theme.text)
                                .font_weight(gpui::FontWeight::MEDIUM)
                                .cursor_pointer()
                                .hover(|s| s.bg(theme.hover))
                                .active(|s| s.bg(theme.active))
                                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                                .on_click(move |_, _, cx| {
                                    let _ = sh.update(cx, |this, cx| {
                                        this.toggle_rate_limit_backup_dropdown(cx);
                                    });
                                })
                                .flex()
                                .flex_row()
                                .items_center()
                                .gap(px(6.))
                                .child("切换其他引擎")
                                .child(
                                    svg()
                                        .path(if dropdown_open {
                                            IconName::ChevronUp.path()
                                        } else {
                                            IconName::ChevronDown.path()
                                        })
                                        .size(px(14.))
                                        .text_color(theme.text_muted),
                                )
                        })
                        // Pure engine-only inline dropdown (ZERO duplicate model/thinking chips)
                        .when(dropdown_open, |row| {
                            row.child(
                                div()
                                    .id("rate-limit-backup-engine-dropdown")
                                    .absolute()
                                    .left_0()
                                    .bottom_full()
                                    .mb(px(8.))
                                    .w(px(320.))
                                    .p(px(8.))
                                    .rounded(px(12.))
                                    .bg(theme.floating)
                                    .border_1()
                                    .border_color(theme.line_strong)
                                    .shadow(theme.sh_floating.clone())
                                    .occlude()
                                    .on_mouse_down(MouseButton::Left, |_, _, cx| {
                                        cx.stop_propagation();
                                    })
                                    .flex()
                                    .flex_col()
                                    .gap(px(4.))
                                    .child(
                                        div()
                                            .px(px(8.))
                                            .py(px(4.))
                                            .border_b_1()
                                            .border_color(theme.line)
                                            .flex()
                                            .flex_row()
                                            .items_center()
                                            .justify_between()
                                            .child(
                                                div()
                                                    .font_weight(gpui::FontWeight::SEMIBOLD)
                                                    .text_color(theme.text)
                                                    .child("选备用引擎"),
                                            )
                                            .child(
                                                div()
                                                    .text_color(theme.text_faint)
                                                    .child("底部改模型"),
                                            ),
                                    )
                                    .children(proj.alternative_engines.iter().map(|cand| {
                                        let sh = shell.clone();
                                        let target_h = cand.harness;
                                        let is_partial = proj.is_partial_or_verify;
                                        div()
                                            .id(SharedString::from(format!(
                                                "btn-rl-stage-engine-{}",
                                                target_h.code()
                                            )))
                                            .w_full()
                                            .px(px(10.))
                                            .py(px(8.))
                                            .rounded(px(8.))
                                            .cursor_pointer()
                                            .hover(|s| s.bg(theme.hover))
                                            .active(|s| s.bg(theme.active))
                                            .on_click(move |_, _, cx| {
                                                let _ = sh.update(cx, |this, cx| {
                                                    this.stage_handoff_from_rate_limit(
                                                        target_h,
                                                        is_partial,
                                                        cx,
                                                    );
                                                });
                                            })
                                            .flex()
                                            .flex_row()
                                            .items_center()
                                            .justify_between()
                                            .gap(px(8.))
                                            .child(
                                                div()
                                                    .flex()
                                                    .flex_row()
                                                    .items_center()
                                                    .gap(px(8.))
                                                    .child(render_engine_badge(theme, target_h))
                                                    .child(
                                                        div()
                                                            .font_weight(gpui::FontWeight::SEMIBOLD)
                                                            .text_color(theme.text)
                                                            .child(display_harness_name(target_h)),
                                                    ),
                                            )
                                            .child(
                                                div()
                                                    .text_color(if cand.blocked_reason.is_some() {
                                                        theme
                                                            .signal(
                                                                workbench_core::theme::SignalPriority::Pending,
                                                            )
                                                            .ink
                                                    } else {
                                                        theme.text_muted
                                                    })
                                                    .truncate()
                                                    .child(
                                                        cand.blocked_reason
                                                            .clone()
                                                            .unwrap_or_else(|| {
                                                                cand.default_model_label.clone()
                                                            }),
                                                    ),
                                            )
                                    })),
                            )
                        }),
                )
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(4.))
                        .child({
                            let sh = shell.clone();
                            div()
                                .id("btn-rate-limit-view-usage")
                                .h(px(32.))
                                .px(px(10.))
                                .rounded(px(6.))
                                .cursor_pointer()
                                .hover(|s| s.bg(theme.hover))
                                .active(|s| s.bg(theme.active))
                                .on_click(move |_, _, cx| {
                                    let _ = sh.update(cx, |this, cx| {
                                        this.open_usage_settings_or_quota(cx);
                                    });
                                })
                                .flex()
                                .items_center()
                                .gap(px(5.))
                                .text_color(theme.text_muted)
                                .child(
                                    svg()
                                        .path(IconName::Gauge.path())
                                        .size(px(14.))
                                        .text_color(theme.text_faint),
                                )
                                .child("用量")
                        })
                        .child({
                            let sh = shell;
                            let tid = source_tid;
                            div()
                                .id("btn-rate-limit-dismiss")
                                .h(px(32.))
                                .px(px(10.))
                                .rounded(px(6.))
                                .cursor_pointer()
                                .hover(|s| s.bg(theme.hover))
                                .active(|s| s.bg(theme.active))
                                .on_click(move |_, _, cx| {
                                    let t = tid.clone();
                                    let _ = sh.update(cx, |this, cx| {
                                        this.dismiss_rate_limit_notice(t, cx);
                                    });
                                })
                                .flex()
                                .items_center()
                                .gap(px(4.))
                                .text_color(theme.text_muted)
                                .child(
                                    svg()
                                        .path(IconName::X.path())
                                        .size(px(14.))
                                        .text_color(theme.text_faint),
                                )
                                .child("忽略")
                        }),
                ),
        )
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use workbench_core::model::{HandoffTriggerKind, RateLimitKind};

    use super::*;

    fn sample_edge(mode: HandoffMode) -> ThreadHandoffEdge {
        ThreadHandoffEdge {
            id: "edge-1".into(),
            chain_id: "chain-internal-99".into(),
            ordinal: 1,
            from_thread_id: "thr_secret_from_01".into(),
            from_harness: HarnessKind::Codex,
            from_model_id: Some("gpt-5.4".into()),
            from_item_seq: 4,
            to_thread_id: "thr_secret_to_02".into(),
            to_harness: HarnessKind::Pi,
            to_model_id: Some("claude-sonnet-4".into()),
            to_thinking_level: Some(ThinkingLevel::High),
            to_start_item_seq: 1,
            trigger_kind: HandoffTriggerKind::ManualSwitch,
            handoff_mode: mode,
            source_user_item_id: None,
            from_cwd: None,
            from_git_branch: None,
            from_git_head_sha: None,
            carried_bytes: 3072,
            omitted_turns: 2,
            created_at_ms: 1_770_000_000_000,
            drift_summary: Some("已修改 src/lib.rs ⟦SB1:[\"noise\"]⟧".into()),
            carried_preview: Some("已完成定位 ⟦SB1:[\"hidden\"]⟧".into()),
        }
    }

    #[test]
    fn wo_154_divider_projection_hides_internal_ids_strips_sb1_and_enforces_15px() {
        let fresh = build_handoff_divider_projection(&sample_edge(HandoffMode::FreshThread));
        assert_eq!(fresh.action_label, "Pi 接力");
        assert!(fresh.min_font_px >= 15.0);
        assert!(!fresh.action_label.contains("thr_"));
        assert!(!fresh.short_summary.contains("thr_"));
        assert!(!fresh.target_spec.contains("thr_"));
        assert!(!fresh.context_tier_label.contains("thr_"));
        assert!(!fresh.carried_preview.as_deref().unwrap_or("").contains("⟦SB1"));
        assert!(!fresh.drift_summary.as_deref().unwrap_or("").contains("⟦SB1"));

        let resumed = build_handoff_divider_projection(&sample_edge(HandoffMode::ResumeExisting));
        assert_eq!(resumed.action_label, "恢复原 Pi 会话");
        assert!(resumed.min_font_px >= 15.0);

        // Source discipline guard: conversation stream MUST NOT inject redundant episode header rows.
        let stream_src = include_str!("mod.rs");
        assert!(stream_src.contains("render_handoff_divider_card"));
        assert!(stream_src.contains("render_rate_limit_notice_card"));
        assert!(!stream_src.contains("handoff-episode-header"));
    }

    #[test]
    fn wo_154_rate_limit_card_projection_modes_honest_no_rollback_and_no_model_chips() {
        let models = vec![
            ModelOption {
                id: "claude-sonnet-4".into(),
                label: "Claude Sonnet 4".into(),
                harness: HarnessKind::Pi,
                context_window_tokens: Some(200_000),
                supports_image: Some(true),
                supported_thinking_levels: vec![ThinkingLevel::High],
            },
            ModelOption {
                id: "gemini-2.5-pro".into(),
                label: "Gemini 2.5 Pro".into(),
                harness: HarnessKind::Agy,
                context_window_tokens: Some(1_000_000),
                supports_image: Some(true),
                supported_thinking_levels: vec![ThinkingLevel::High],
            },
        ];
        let defaults = BTreeMap::new();
        let now = 1_770_000_000_000_i64;

        let clean_notice = RateLimitNoticeState {
            thread_id: "t1".into(),
            limited_harness: HarnessKind::Codex,
            limited_model_id: Some("gpt-5.4".into()),
            kind: RateLimitKind::QuotaExhausted,
            title: "Codex 额度已耗尽".into(),
            diagnostic_summary: "usageLimitExceeded".into(),
            resets_at_ms: Some(now + 125_000),
            action_mode: RateLimitActionMode::ReplayCleanTurn {
                source_user_item_id: "u-1".into(),
            },
            partial_changed_files: Vec::new(),
            source_has_images: false,
            detected_at_ms: now,
        };
        let clean = build_rate_limit_card_projection(&clean_notice, None, &models, &defaults, now);
        assert!(clean.min_font_px >= 15.0);
        assert_eq!(clean.countdown_label.as_deref(), Some("02:05"));
        assert_eq!(clean.honest_note, None);
        assert_eq!(
            clean.primary_backup.as_ref().map(|b| b.harness),
            Some(HarnessKind::Pi)
        );
        assert_eq!(
            clean.primary_backup.as_ref().map(|b| b.handoff_mode),
            Some(HandoffMode::FreshThread)
        );
        assert!(clean
            .alternative_engines
            .iter()
            .all(|b| b.harness != HarnessKind::Codex));
        assert!(clean.primary_button_label.is_some());

        // P2-3: When an earlier resumable Pi segment exists on the chain, primary backup selects
        // `ResumeExisting` instead of hardcoding `FreshThread`.
        let chain_with_earlier_pi = HandoffChainSnapshot {
            chain_id: "ch-rl".into(),
            head_thread_id: "t1".into(),
            title: "RL".into(),
            segments: vec![
                workbench_core::model::HandoffSegmentSummary {
                    thread_id: "t-pi-old".into(),
                    harness: HarnessKind::Pi,
                    model_id: Some("claude-sonnet-4".into()),
                    thinking_level: Some(ThinkingLevel::High),
                    has_native_session: true,
                    is_head: false,
                    turn_count: 1,
                    updated_at_ms: now - 1000,
                },
                workbench_core::model::HandoffSegmentSummary {
                    thread_id: "t1".into(),
                    harness: HarnessKind::Codex,
                    model_id: Some("gpt-5.4".into()),
                    thinking_level: Some(ThinkingLevel::High),
                    has_native_session: true,
                    is_head: true,
                    turn_count: 1,
                    updated_at_ms: now,
                },
            ],
            edges: Vec::new(),
            episodes: Vec::new(),
        };
        let resumed = build_rate_limit_card_projection(
            &clean_notice,
            Some(&chain_with_earlier_pi),
            &models,
            &defaults,
            now,
        );
        assert_eq!(
            resumed.primary_backup.as_ref().map(|b| b.handoff_mode),
            Some(HandoffMode::ResumeExisting)
        );
        assert_eq!(resumed.primary_button_label.as_deref(), Some("用 Pi 恢复重试"));

        // P2-4: Source turn carrying images blocks a known text-only default model and promotes
        // the vision-capable fallback candidate.
        let text_only_models = vec![
            ModelOption {
                id: "deepseek-r1-text-only".into(),
                label: "DeepSeek R1".into(),
                harness: HarnessKind::Pi,
                context_window_tokens: Some(128_000),
                supports_image: Some(false),
                supported_thinking_levels: vec![ThinkingLevel::High],
            },
            ModelOption {
                id: "gemini-2.5-pro".into(),
                label: "Gemini 2.5 Pro".into(),
                harness: HarnessKind::Agy,
                context_window_tokens: Some(1_000_000),
                supports_image: Some(true),
                supported_thinking_levels: vec![ThinkingLevel::High],
            },
        ];
        let mut img_notice = clean_notice.clone();
        img_notice.source_has_images = true;
        let img_proj =
            build_rate_limit_card_projection(&img_notice, None, &text_only_models, &defaults, now);
        assert!(img_proj.alternative_engines[0].blocked_reason.is_some());
        assert_eq!(
            img_proj.primary_backup.as_ref().map(|b| b.harness),
            Some(HarnessKind::Agy)
        );

        let mut partial_notice = clean_notice.clone();
        partial_notice.action_mode = RateLimitActionMode::ContinueFromPartial;
        partial_notice.partial_changed_files = vec!["src/main.rs".into()];
        let partial =
            build_rate_limit_card_projection(&partial_notice, None, &models, &defaults, now);
        assert!(partial.is_partial_or_verify);
        let note = partial.honest_note.expect("partial card must carry honest no-rollback note");
        assert!(note.contains("绝不自动回滚"));
        assert!(note.contains("src/main.rs"));

        let mut verify_notice = clean_notice;
        verify_notice.action_mode = RateLimitActionMode::VerifyOnly;
        let verify =
            build_rate_limit_card_projection(&verify_notice, None, &models, &defaults, now);
        assert_eq!(verify.primary_button_label, None);
        assert!(verify.honest_note.is_some());
    }
}
