//! Cross-engine handoff Composer & Quota popover UI components (`WO-154`):
//! - Quota popover `relay` slot (plugs directly into WO-148's reserved `relay: Option<AnyElement>`
//!   slot in `usage_bar.rs`): strictly engine-only triggers, ZERO duplicate model/thinking chips.
//! - Band 1 `QuotaRecoveredBanner` (Composer top cap when an earlier rate-limited engine recovers).
//! - Band 2 `StagedHandoffTray` (Commit-on-Send draft staging strip with optional Clean/Resume
//!   toggle and one-click rate-limit execute button).
//! - `ReturnDualChoicePopover` (pure dual-choice sheet when returning to an earlier chain engine,
//!   dynamically putting the recommended mode first based on workspace drift, ZERO model chips).
//! - Searchable model filtering helper for Pi's 200+ models in the native model popover.
//! - Typography redline: ALL readable text strictly `>= 15px`.

use std::collections::{BTreeMap, BTreeSet};

use gpui::{
    AnyElement, Context, Entity, Global, InteractiveElement, IntoElement, MouseButton,
    ParentElement, SharedString, StatefulInteractiveElement, Styled, div,
    prelude::FluentBuilder as _, px, svg,
};
use gpui_component::input::InputState;
use gpui_component::tooltip::Tooltip;
use gpui_kit_assets::IconName;
use workbench_core::model::{
    HandoffMode, HarnessDefaultConfig, HarnessKind, ModelOption, QuotaRecoveredBannerState,
    SwitchAvailabilityGate, ThinkingLevel, display_harness_name, short_harness_badge,
};

use crate::composer::ComposerUsageMetricsState;
use crate::layout::WorkbenchShell;
use crate::sidebar::render_engine_badge;
use crate::theme::GpuiTheme;

/// Minimum readable UI font size across all WO-154 composer & quota handoff controls (`15px`).
pub const HANDOFF_COMPOSER_MIN_FONT_PX: f32 = 15.0;

/// Uncommitted Commit-on-Send handoff target staged in the active thread's Composer (`0` SQL writes
/// until the user sends a message or clicks retry/continue).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StagedHandoffTarget {
    pub source_thread_id: String,
    pub target_harness: HarnessKind,
    pub model_id: Option<String>,
    pub model_label: String,
    pub thinking_level: ThinkingLevel,
    pub handoff_mode: HandoffMode,
    pub has_earlier_session: bool,
    /// `Some(false)` when staged from a clean rate-limit card; `Some(true)` when staged from a
    /// partial-activity rate-limit card; `None` for manual switch / quota recovery return.
    pub from_rate_limit_partial: Option<bool>,
}

/// Interactive state for the pure dual-choice sheet shown when returning to an engine that
/// previously participated in the active handoff chain.
#[derive(Debug, Clone, PartialEq, Eq)]
#[allow(dead_code)]
pub struct ReturnDualChoiceState {
    pub target_harness: HarnessKind,
    pub earlier_thread_id: String,
    pub missed_turns_count: usize,
    pub changed_files_count: usize,
    pub workspace_drifted: bool,
    pub selected_mode: HandoffMode,
}

/// Per-frame global snapshot pushed from `WorkbenchShell::render` into `render_composer_card`
/// and `usage_bar::render_usage_metrics_popover` (`WO-154`).
#[derive(Clone)]
pub struct ComposerHandoffState {
    pub active_thread_id: Option<String>,
    pub committed_harness: HarnessKind,
    pub switch_gate: SwitchAvailabilityGate,
    pub staged_target: Option<StagedHandoffTarget>,
    pub earlier_harnesses: BTreeSet<HarnessKind>,
    pub quota_recovered_banner: Option<QuotaRecoveredBannerState>,
    pub return_dual_choice: Option<ReturnDualChoiceState>,
    /// True briefly after switching target engine from ANY entry point (Quota panel, RateLimit
    /// card, or Composer harness picker) so the bottom native Model & Thinking buttons visually
    /// pulse/highlight as the single place to tweak model/thinking.
    pub native_controls_highlighted: bool,
    pub model_search_input: Option<Entity<InputState>>,
    pub model_search_query: String,
    pub default_model_labels: BTreeMap<HarnessKind, String>,
}

impl Default for ComposerHandoffState {
    fn default() -> Self {
        Self {
            active_thread_id: None,
            committed_harness: HarnessKind::Codex,
            switch_gate: SwitchAvailabilityGate::Available,
            staged_target: None,
            earlier_harnesses: BTreeSet::new(),
            quota_recovered_banner: None,
            return_dual_choice: None,
            native_controls_highlighted: false,
            model_search_input: None,
            model_search_query: String::new(),
            default_model_labels: BTreeMap::new(),
        }
    }
}

impl Global for ComposerHandoffState {}

/// Pure, GPUI-free projection for one engine-only relay button inside the WO-148 Quota popover.
#[derive(Debug, Clone, PartialEq)]
#[allow(dead_code)]
pub struct QuotaRelayEntryProjection {
    pub harness: HarnessKind,
    pub engine_name: &'static str,
    pub default_model_label: String,
    pub is_staged: bool,
    pub has_earlier_session: bool,
    pub min_font_px: f32,
}

/// Evaluates whether the Composer engine switch is available for the active session.
pub const fn evaluate_switch_availability_gate(
    is_remote: bool,
    is_archived: bool,
    is_running: bool,
    has_pending_interactions: bool,
    has_active_bg_work: bool,
) -> SwitchAvailabilityGate {
    if is_remote {
        SwitchAvailabilityGate::DisabledRemotePeer
    } else if is_archived {
        SwitchAvailabilityGate::DisabledArchived
    } else if has_pending_interactions {
        SwitchAvailabilityGate::DisabledPendingInteraction
    } else if has_active_bg_work {
        SwitchAvailabilityGate::DisabledBackgroundWork
    } else if is_running {
        SwitchAvailabilityGate::DisabledRunning
    } else {
        SwitchAvailabilityGate::Available
    }
}

/// Builds engine-only relay entries for the Quota popover `relay` slot (strictly excludes the
/// current committed harness and carries ZERO nested model/thinking chip lists).
#[allow(dead_code)]
pub fn build_quota_relay_entries(
    committed_harness: HarnessKind,
    staged_harness: Option<HarnessKind>,
    earlier_harnesses: &BTreeSet<HarnessKind>,
    available_models: &[ModelOption],
    harness_defaults: &BTreeMap<HarnessKind, HarnessDefaultConfig>,
) -> Vec<QuotaRelayEntryProjection> {
    [HarnessKind::Codex, HarnessKind::Pi, HarnessKind::Agy]
        .into_iter()
        .filter(|&h| h != committed_harness)
        .map(|harness| {
            let default_model_label = harness_defaults
                .get(&harness)
                .and_then(|c| c.model_id.as_deref())
                .and_then(|mid| {
                    available_models
                        .iter()
                        .find(|m| m.harness == harness && m.id == mid)
                        .map(|m| m.label.clone())
                        .or_else(|| Some(mid.to_string()))
                })
                .or_else(|| {
                    available_models
                        .iter()
                        .find(|m| m.harness == harness)
                        .map(|m| m.label.clone())
                })
                .unwrap_or_else(|| format!("{} 默认", short_harness_badge(harness)));
            QuotaRelayEntryProjection {
                harness,
                engine_name: short_harness_badge(harness),
                default_model_label,
                is_staged: staged_harness == Some(harness),
                has_earlier_session: earlier_harnesses.contains(&harness),
                min_font_px: HANDOFF_COMPOSER_MIN_FONT_PX,
            }
        })
        .collect()
}

/// Case-insensitive multi-token filter for the native searchable model dropdown (supports Pi's
/// 200+ models across provider/model IDs and display labels).
pub fn filter_searchable_models<'a>(models: &'a [ModelOption], query: &str) -> Vec<&'a ModelOption> {
    let trimmed = query.trim();
    if trimmed.is_empty() {
        return models.iter().collect();
    }
    let terms: Vec<String> = trimmed
        .split_whitespace()
        .map(|t| t.to_ascii_lowercase())
        .collect();
    models
        .iter()
        .filter(|m| {
            let id_lower = m.id.to_ascii_lowercase();
            let label_lower = m.label.to_ascii_lowercase();
            terms
                .iter()
                .all(|term| id_lower.contains(term) || label_lower.contains(term))
        })
        .collect()
}

/// Renders the WO-148 `relay: Option<gpui::AnyElement>` slot inside the Quota popover (`WO-154`).
///
/// Strict UI discipline:
/// - Engine-only triggers (Codex / Pi / Agy excluding current engine), ZERO nested model/thinking
///   chips.
/// - Clicking stages the target engine with its default config, dismisses the Quota popover, and
///   highlights the bottom Composer native searchable model dropdown & thinking selector.
/// - All text strictly `>= 15px`.
pub(crate) fn render_quota_popover_relay_slot(
    theme: &GpuiTheme,
    usage_state: &ComposerUsageMetricsState,
    cx: &mut Context<WorkbenchShell>,
) -> Option<AnyElement> {
    if usage_state.is_remote {
        return None;
    }
    let handoff = cx.try_global::<ComposerHandoffState>()?.clone();
    handoff.active_thread_id.as_ref()?;
    let font_px = theme.typo.ui_sm_size.max(HANDOFF_COMPOSER_MIN_FONT_PX);
    let can_switch = handoff.switch_gate.is_available();
    let disabled_tip = handoff.switch_gate.disabled_tooltip();
    let other_harnesses: Vec<HarnessKind> = [HarnessKind::Codex, HarnessKind::Pi, HarnessKind::Agy]
        .into_iter()
        .filter(|&h| h != handoff.committed_harness)
        .collect();

    Some(
        div()
            .id("quota-popover-relay-slot")
            .w_full()
            .pt(px(10.))
            .border_t_1()
            .border_color(theme.line)
            .flex()
            .flex_col()
            .gap(px(8.))
            .text_size(px(font_px))
            .child(
                div()
                    .w_full()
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
                            .gap(px(6.))
                            .text_color(theme.text_muted)
                            .font_weight(gpui::FontWeight::MEDIUM)
                            .child(
                                svg()
                                    .path(IconName::ArrowRight.path())
                                    .size(px(15.))
                                    .text_color(theme.accent_ink),
                            )
                            .child("跨引擎原地接力"),
                    )
                    .child(
                        div()
                            .text_color(theme.text_faint)
                            .child(if can_switch {
                                "选引擎后在底部调模型"
                            } else {
                                "当前不可切换"
                            }),
                    ),
            )
            .child(
                div()
                    .w_full()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(8.))
                    .children(other_harnesses.into_iter().map(|target_h| {
                        let is_staged = handoff
                            .staged_target
                            .as_ref()
                            .is_some_and(|s| s.target_harness == target_h);
                        let has_earlier = handoff.earlier_harnesses.contains(&target_h);
                        let default_hint = handoff
                            .default_model_labels
                            .get(&target_h)
                            .cloned()
                            .unwrap_or_else(|| short_harness_badge(target_h).to_string());
                        let tip = if let Some(reason) = disabled_tip {
                            reason.to_string()
                        } else if has_earlier {
                            format!(
                                "切回 {}（默认 {} · 可选恢复原会话或干净接力）",
                                display_harness_name(target_h),
                                default_hint
                            )
                        } else {
                            format!(
                                "切换至 {} 接力（默认 {} · 底部可搜改模型）",
                                display_harness_name(target_h),
                                default_hint
                            )
                        };
                        div()
                            .id(SharedString::from(format!(
                                "btn-quota-relay-{}",
                                target_h.code()
                            )))
                            .flex_1()
                            .min_w(px(0.))
                            .h(px(36.))
                            .px(px(10.))
                            .rounded(px(8.))
                            .bg(if is_staged {
                                theme.beacon
                            } else {
                                theme.inset
                            })
                            .border_1()
                            .border_color(if is_staged {
                                theme.brand
                            } else {
                                theme.line_strong
                            })
                            .tooltip(move |window, cx| Tooltip::new(tip.clone()).build(window, cx))
                            .when(can_switch, |btn| {
                                btn.cursor_pointer()
                                    .hover(|s| s.bg(theme.hover))
                                    .active(|s| s.bg(theme.active))
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        this.stage_handoff_from_quota_panel(target_h, cx);
                                    }))
                            })
                            .when(!can_switch, |btn| btn.opacity(0.5))
                            .flex()
                            .flex_row()
                            .items_center()
                            .justify_center()
                            .gap(px(7.))
                            .child(render_engine_badge(theme, target_h))
                            .child(
                                div()
                                    .font_weight(gpui::FontWeight::SEMIBOLD)
                                    .text_color(if is_staged {
                                        theme.accent_ink
                                    } else {
                                        theme.text
                                    })
                                    .truncate()
                                    .child(short_harness_badge(target_h)),
                            )
                            .when(has_earlier && !is_staged, |btn| {
                                btn.child(
                                    svg()
                                        .path(IconName::RotateCcw.path())
                                        .size(px(13.))
                                        .flex_shrink_0()
                                        .text_color(theme.text_faint),
                                )
                            })
                    })),
            )
            .into_any_element(),
    )
}

/// Renders Band 1 Composer top-cap `QuotaRecoveredBanner` (Contract D, `>= 15px`, single row).
pub(crate) fn render_quota_recovered_banner(
    theme: &GpuiTheme,
    banner: &QuotaRecoveredBannerState,
    cx: &mut Context<WorkbenchShell>,
) -> AnyElement {
    let font_px = theme.typo.ui_sm_size.max(HANDOFF_COMPOSER_MIN_FONT_PX);
    let recovered_name = short_harness_badge(banner.recovered_harness);
    let sub_text = if banner.workspace_drifted {
        format!("· 期间改过 {} 文件", banner.changed_files_count)
    } else if banner.missed_turns_count > 0 {
        format!("· 期间完成 {} 轮", banner.missed_turns_count)
    } else {
        "· 可随时切回".to_string()
    };
    let cta_label = if banner.workspace_drifted {
        format!("切回 {recovered_name}")
    } else {
        "切回原会话".to_string()
    };
    let chain_id_dismiss = banner.chain_id.clone();
    let cycle_key_dismiss = banner.cycle_key.clone();

    div()
        .id("composer-quota-recovered-banner")
        .w_full()
        .min_h(px(44.))
        .px(px(14.))
        .py(px(6.))
        .bg(theme.good.opacity(0.10))
        .border_b_1()
        .border_color(theme.line)
        .flex()
        .flex_row()
        .items_center()
        .justify_between()
        .gap(px(10.))
        .text_size(px(font_px))
        .font_features(theme.tabular_nums())
        .child(
            div()
                .flex_1()
                .min_w(px(0.))
                .flex()
                .flex_row()
                .items_center()
                .gap(px(8.))
                .overflow_hidden()
                .child(div().size(px(8.)).rounded_full().bg(theme.good).flex_shrink_0())
                .child(render_engine_badge(theme, banner.recovered_harness))
                .child(
                    div()
                        .font_weight(gpui::FontWeight::SEMIBOLD)
                        .text_color(theme.text)
                        .flex_shrink_0()
                        .child(format!("{recovered_name} 额度已恢复")),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w(px(0.))
                        .text_color(theme.text_muted)
                        .truncate()
                        .child(sub_text),
                ),
        )
        .child(
            div()
                .flex_shrink_0()
                .flex()
                .flex_row()
                .items_center()
                .gap(px(6.))
                .child(
                    div()
                        .id("btn-quota-banner-return")
                        .h(px(32.))
                        .px(px(10.))
                        .rounded(px(6.))
                        .bg(theme.brand)
                        .text_color(theme.brand_fg)
                        .font_weight(gpui::FontWeight::SEMIBOLD)
                        .cursor_pointer()
                        .hover(|s| s.bg(theme.brand_hover))
                        .active(|s| s.bg(theme.brand_press))
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.open_return_dual_choice_from_banner(cx);
                        }))
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(4.))
                        .child(cta_label)
                        .child(
                            svg()
                                .path(IconName::ChevronDown.path())
                                .size(px(14.))
                                .text_color(theme.brand_fg),
                        ),
                )
                .child(
                    div()
                        .id("btn-quota-banner-dismiss")
                        .size(px(32.))
                        .rounded(px(6.))
                        .cursor_pointer()
                        .hover(|s| s.bg(theme.hover))
                        .active(|s| s.bg(theme.active))
                        .tooltip(|window, cx| {
                            Tooltip::new("本重置周期内不再提醒，保持当前引擎").build(window, cx)
                        })
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.dismiss_quota_recovered_banner(
                                chain_id_dismiss.clone(),
                                cycle_key_dismiss.clone(),
                                cx,
                            );
                        }))
                        .flex()
                        .items_center()
                        .justify_center()
                        .child(
                            svg()
                                .path(IconName::X.path())
                                .size(px(15.))
                                .text_color(theme.text_muted),
                        ),
                ),
        )
        .into_any_element()
}

/// Renders Band 2 `StagedHandoffTray` above the Composer textarea when a cross-engine handoff is
/// staged for Commit-on-Send (`>= 15px`, zero SQL writes until send/retry).
pub(crate) fn render_staged_handoff_tray(
    theme: &GpuiTheme,
    staged: &StagedHandoffTarget,
    cx: &mut Context<WorkbenchShell>,
) -> AnyElement {
    let font_px = theme.typo.ui_sm_size.max(HANDOFF_COMPOSER_MIN_FONT_PX);
    let target_name = short_harness_badge(staged.target_harness);
    let summary = if staged.has_earlier_session && staged.handoff_mode == HandoffMode::ResumeExisting {
        format!(
            "恢复原 {target_name}（{} · {}）",
            staged.model_label,
            staged.thinking_level.label()
        )
    } else {
        format!(
            "{target_name} · {} · {} 接力",
            staged.model_label,
            staged.thinking_level.label()
        )
    };

    div()
        .id("composer-staged-handoff-tray")
        .w_full()
        .px(px(14.))
        .py(px(8.))
        .bg(theme.beacon)
        .border_b_1()
        .border_color(theme.line)
        .flex()
        .flex_row()
        .items_center()
        .justify_between()
        .flex_wrap()
        .gap(px(8.))
        .text_size(px(font_px))
        .child(
            div()
                .flex_1()
                .min_w(px(0.))
                .flex()
                .flex_row()
                .items_center()
                .gap(px(8.))
                .child(render_engine_badge(theme, staged.target_harness))
                .child(
                    div()
                        .text_color(theme.text)
                        .flex_shrink_0()
                        .child("下条将由"),
                )
                .child(
                    div()
                        .min_w(px(0.))
                        .font_weight(gpui::FontWeight::SEMIBOLD)
                        .text_color(theme.accent_ink)
                        .truncate()
                        .child(summary),
                ),
        )
        .child(
            div()
                .flex_shrink_0()
                .flex()
                .flex_row()
                .items_center()
                .gap(px(6.))
                .when(staged.has_earlier_session, |row| {
                    let is_fresh = staged.handoff_mode == HandoffMode::FreshThread;
                    row.child(
                        div()
                            .p(px(2.))
                            .rounded(px(6.))
                            .bg(theme.inset)
                            .border_1()
                            .border_color(theme.line)
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap(px(2.))
                            .child(
                                div()
                                    .id("btn-staged-mode-fresh")
                                    .h(px(28.))
                                    .px(px(8.))
                                    .rounded(px(4.))
                                    .cursor_pointer()
                                    .when(is_fresh, |b| {
                                        b.bg(theme.raised)
                                            .font_weight(gpui::FontWeight::SEMIBOLD)
                                            .text_color(theme.text)
                                    })
                                    .when(!is_fresh, |b| b.text_color(theme.text_muted))
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.set_staged_handoff_mode(HandoffMode::FreshThread, cx);
                                    }))
                                    .flex()
                                    .items_center()
                                    .child("干净"),
                            )
                            .child(
                                div()
                                    .id("btn-staged-mode-resume")
                                    .h(px(28.))
                                    .px(px(8.))
                                    .rounded(px(4.))
                                    .cursor_pointer()
                                    .when(!is_fresh, |b| {
                                        b.bg(theme.raised)
                                            .font_weight(gpui::FontWeight::SEMIBOLD)
                                            .text_color(theme.text)
                                    })
                                    .when(is_fresh, |b| b.text_color(theme.text_muted))
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.set_staged_handoff_mode(
                                            HandoffMode::ResumeExisting,
                                            cx,
                                        );
                                    }))
                                    .flex()
                                    .items_center()
                                    .child("恢复"),
                            ),
                    )
                })
                .when_some(staged.from_rate_limit_partial, |row, is_partial| {
                    let cta = if is_partial {
                        format!("用 {target_name} 续跑")
                    } else {
                        format!("用 {target_name} 重试")
                    };
                    row.child(
                        div()
                            .id("btn-staged-exec-rate-limit")
                            .h(px(32.))
                            .px(px(10.))
                            .rounded(px(6.))
                            .bg(theme.brand)
                            .text_color(theme.brand_fg)
                            .font_weight(gpui::FontWeight::SEMIBOLD)
                            .cursor_pointer()
                            .hover(|s| s.bg(theme.brand_hover))
                            .active(|s| s.bg(theme.brand_press))
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.execute_staged_rate_limit_handoff(cx);
                            }))
                            .flex()
                            .items_center()
                            .child(cta),
                    )
                })
                .child(
                    div()
                        .id("btn-cancel-staged-handoff")
                        .size(px(32.))
                        .rounded(px(6.))
                        .cursor_pointer()
                        .hover(|s| s.bg(theme.hover))
                        .active(|s| s.bg(theme.active))
                        .tooltip(|window, cx| {
                            Tooltip::new("取消待接力暂存，继续沿用原引擎").build(window, cx)
                        })
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.cancel_staged_handoff(cx);
                        }))
                        .flex()
                        .items_center()
                        .justify_center()
                        .child(
                            svg()
                                .path(IconName::X.path())
                                .size(px(15.))
                                .text_color(theme.text_muted),
                        ),
                ),
        )
        .into_any_element()
}

/// Renders the pure dual-choice sheet when returning to an earlier engine in the chain (`>= 15px`,
/// ZERO duplicate model/thinking chips — links directly to the bottom native selectors).
pub(crate) fn render_return_dual_choice_popover(
    theme: &GpuiTheme,
    dual: &ReturnDualChoiceState,
    host_width: f32,
    cx: &mut Context<WorkbenchShell>,
) -> AnyElement {
    let font_px = theme.typo.ui_sm_size.max(HANDOFF_COMPOSER_MIN_FONT_PX);
    let target_name = short_harness_badge(dual.target_harness);
    let pop_w = host_width.min(540.0).max(320.0);
    let drifted = dual.workspace_drifted;

    let facts_text = if drifted {
        format!(
            "离开期间完成 {} 轮对话，改动 {} 个文件。",
            dual.missed_turns_count, dual.changed_files_count
        )
    } else {
        format!(
            "离开期间完成 {} 轮对话，工作区无代码改动。",
            dual.missed_turns_count
        )
    };

    let render_choice_card = |mode: HandoffMode,
                              title: String,
                              badge: &'static str,
                              recommended: bool,
                              desc: &'static str,
                              drift_warn: Option<&'static str>,
                              cx: &mut Context<WorkbenchShell>| {
        let chosen = dual.selected_mode == mode;
        let id = match mode {
            HandoffMode::FreshThread => "btn-dual-choice-fresh",
            HandoffMode::ResumeExisting => "btn-dual-choice-resume",
        };
        div()
            .id(id)
            .w_full()
            .px(px(14.))
            .py(px(12.))
            .rounded(px(10.))
            .bg(if chosen { theme.raised } else { theme.panel })
            .border_1()
            .border_color(if chosen {
                theme.brand
            } else {
                theme.line_strong
            })
            .cursor_pointer()
            .hover(|s| s.bg(theme.hover))
            .on_click(cx.listener(move |this, _, _, cx| {
                this.select_return_dual_choice_mode(mode, cx);
            }))
            .flex()
            .flex_col()
            .gap(px(5.))
            .child(
                div()
                    .w_full()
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
                            .child(
                                svg()
                                    .path(if chosen {
                                        IconName::CircleDot.path()
                                    } else {
                                        IconName::Circle.path()
                                    })
                                    .size(px(16.))
                                    .text_color(if chosen {
                                        theme.brand
                                    } else {
                                        theme.text_ghost
                                    }),
                            )
                            .child(
                                div()
                                    .font_weight(gpui::FontWeight::SEMIBOLD)
                                    .text_color(theme.text)
                                    .child(title),
                            ),
                    )
                    .child(
                        div()
                            .px(px(8.))
                            .py(px(1.))
                            .rounded(px(4.))
                            .bg(if recommended {
                                theme.accent_soft
                            } else {
                                theme.inset
                            })
                            .border_1()
                            .border_color(if recommended {
                                theme.caution.opacity(0.32)
                            } else {
                                theme.line
                            })
                            .text_color(if recommended {
                                theme.accent_ink
                            } else {
                                theme.text_faint
                            })
                            .font_weight(if recommended {
                                gpui::FontWeight::SEMIBOLD
                            } else {
                                gpui::FontWeight::NORMAL
                            })
                            .child(badge),
                    ),
            )
            .child(div().pl(px(24.)).text_color(theme.text_muted).child(desc))
            .when_some(drift_warn, |card, warn| {
                card.child(
                    div()
                        .ml(px(24.))
                        .mt(px(2.))
                        .px(px(10.))
                        .py(px(6.))
                        .rounded(px(6.))
                        .bg(theme.caution.opacity(0.11))
                        .border_1()
                        .border_color(theme.caution.opacity(0.32))
                        .text_color(theme.caution)
                        .child(warn),
                )
            })
    };

    let fresh_card = render_choice_card(
        HandoffMode::FreshThread,
        format!("用最新上下文干净接力 {target_name}"),
        if drifted { "推荐 · 防旧缓存漂移" } else { "可选" },
        drifted,
        "新建干净会话并携带最新摘要，完全隔离旧原生上下文中过期代码片段。",
        None,
        cx,
    );
    let resume_card = render_choice_card(
        HandoffMode::ResumeExisting,
        format!("恢复原 {target_name} 会话（补发增量）"),
        if !drifted { "推荐 · 无代码漂移" } else { "保留原记忆" },
        !drifted,
        "原地切回原物理会话继续对话，仅补发离开期间产生的新增量。",
        drifted.then_some("期间有代码改动：系统将置顶漂移警告强制重新读盘。"),
        cx,
    );

    let mut cards_col = div().w_full().flex().flex_col().gap(px(8.));
    if drifted {
        cards_col = cards_col.child(fresh_card).child(resume_card);
    } else {
        cards_col = cards_col.child(resume_card).child(fresh_card);
    }

    div()
        .id("composer-return-dual-choice-popover")
        .absolute()
        .bottom_full()
        .right_0()
        .mb(px(8.))
        .occlude()
        .w(px(pop_w))
        .p(px(12.))
        .rounded(px(12.))
        .bg(theme.floating)
        .border_1()
        .border_color(theme.line_strong)
        .shadow(theme.sh_floating.clone())
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .flex()
        .flex_col()
        .gap(px(10.))
        .text_size(px(font_px))
        .font_features(theme.tabular_nums())
        .child(
            div()
                .w_full()
                .pb(px(8.))
                .border_b_1()
                .border_color(theme.line)
                .flex()
                .flex_row()
                .items_center()
                .justify_between()
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(8.))
                        .font_weight(gpui::FontWeight::SEMIBOLD)
                        .text_color(theme.text)
                        .child(render_engine_badge(theme, dual.target_harness))
                        .child(format!("切回 {target_name} · 选择方式")),
                )
                .child(
                    div()
                        .id("btn-close-return-dual-choice")
                        .size(px(30.))
                        .rounded(px(6.))
                        .cursor_pointer()
                        .hover(|s| s.bg(theme.hover))
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.dismiss_return_dual_choice(cx);
                        }))
                        .flex()
                        .items_center()
                        .justify_center()
                        .child(
                            svg()
                                .path(IconName::X.path())
                                .size(px(15.))
                                .text_color(theme.text_muted),
                        ),
                ),
        )
        .child(
            div()
                .w_full()
                .px(px(12.))
                .py(px(8.))
                .rounded(px(8.))
                .bg(theme.inset)
                .border_1()
                .border_color(theme.line)
                .text_color(theme.text_muted)
                .child(facts_text),
        )
        .child(cards_col)
        .child(
            div()
                .w_full()
                .pt(px(8.))
                .border_t_1()
                .border_color(theme.line)
                .flex()
                .flex_row()
                .items_center()
                .justify_between()
                .gap(px(8.))
                .child(
                    div()
                        .flex_1()
                        .min_w(px(0.))
                        .text_color(theme.text_faint)
                        .truncate()
                        .child("暂存后可用底部原生控件微调模型/思考"),
                )
                .child(
                    div()
                        .id("btn-confirm-return-dual-stage")
                        .h(px(34.))
                        .px(px(12.))
                        .rounded(px(8.))
                        .bg(theme.brand)
                        .text_color(theme.brand_fg)
                        .font_weight(gpui::FontWeight::SEMIBOLD)
                        .cursor_pointer()
                        .hover(|s| s.bg(theme.brand_hover))
                        .active(|s| s.bg(theme.brand_press))
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.confirm_return_dual_choice_stage(cx);
                        }))
                        .flex()
                        .items_center()
                        .child(format!("暂存切回 {target_name}")),
                ),
        )
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wo_154_quota_relay_entries_searchable_model_filter_and_wo_148_slot_wiring() {
        let mut earlier = BTreeSet::new();
        earlier.insert(HarnessKind::Codex);
        let models = vec![
            ModelOption {
                id: "gpt-5.4".into(),
                label: "GPT-5.4".into(),
                harness: HarnessKind::Codex,
                context_window_tokens: Some(256_000),
                supports_image: Some(true),
                supported_thinking_levels: vec![ThinkingLevel::High],
            },
            ModelOption {
                id: "anthropic/claude-sonnet-4".into(),
                label: "Claude Sonnet 4".into(),
                harness: HarnessKind::Pi,
                context_window_tokens: Some(200_000),
                supports_image: Some(true),
                supported_thinking_levels: vec![ThinkingLevel::High],
            },
        ];
        let entries = build_quota_relay_entries(
            HarnessKind::Agy,
            Some(HarnessKind::Codex),
            &earlier,
            &models,
            &BTreeMap::new(),
        );
        assert_eq!(entries.len(), 2);
        assert!(entries.iter().all(|e| e.harness != HarnessKind::Agy));
        assert!(entries.iter().all(|e| e.min_font_px >= 15.0));
        let codex_entry = entries
            .iter()
            .find(|e| e.harness == HarnessKind::Codex)
            .expect("codex relay entry");
        assert!(codex_entry.is_staged);
        assert!(codex_entry.has_earlier_session);

        // Multi-token searchable model filtering across 220 synthetic Pi models.
        let mut catalog: Vec<ModelOption> = (0..220)
            .map(|i| ModelOption {
                id: format!("provider-{}/model-{i}", i % 5),
                label: format!("Provider {} Model {i}", i % 5),
                harness: HarnessKind::Pi,
                context_window_tokens: Some(128_000),
                supports_image: None,
                supported_thinking_levels: Vec::new(),
            })
            .collect();
        catalog.push(ModelOption {
            id: "anthropic/claude-opus-4-6".into(),
            label: "Claude Opus 4.6".into(),
            harness: HarnessKind::Pi,
            context_window_tokens: Some(200_000),
            supports_image: Some(true),
            supported_thinking_levels: vec![ThinkingLevel::High],
        });
        let hits = filter_searchable_models(&catalog, "anthropic opus");
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].id, "anthropic/claude-opus-4-6");

        // SwitchAvailabilityGate priority order.
        assert_eq!(
            evaluate_switch_availability_gate(true, false, false, false, false),
            SwitchAvailabilityGate::DisabledRemotePeer
        );
        assert_eq!(
            evaluate_switch_availability_gate(false, true, false, false, false),
            SwitchAvailabilityGate::DisabledArchived
        );
        assert_eq!(
            evaluate_switch_availability_gate(false, false, false, true, false),
            SwitchAvailabilityGate::DisabledPendingInteraction
        );
        assert_eq!(
            evaluate_switch_availability_gate(false, false, false, false, true),
            SwitchAvailabilityGate::DisabledBackgroundWork
        );
        assert_eq!(
            evaluate_switch_availability_gate(false, false, true, false, false),
            SwitchAvailabilityGate::DisabledRunning
        );
        assert_eq!(
            evaluate_switch_availability_gate(false, false, false, false, false),
            SwitchAvailabilityGate::Available
        );

        // Source-wiring guard: WO-148 reserved `relay` slot in `usage_bar.rs` MUST be wired.
        let usage_bar_src = include_str!("usage_bar.rs");
        assert!(usage_bar_src.contains("render_quota_popover_relay_slot"));
    }
}
