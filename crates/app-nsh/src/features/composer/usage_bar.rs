//! Session-bottom usage/context/quota metrics strip, local-timezone reset countdowns,
//! detail popovers (`Quota` / `Context` / `LongSessionHelp`), and reusable `estimate_quota`
//! pure helpers shared with `215` (`features/settings_extra/**`) (`WO-208`, `WO-007`, `WO-101`).
//!
//! Strict honesty & platform invariants:
//! - Any unmeasured telemetry field renders as `—` / `未知` (never fabricated zeroes).
//! - Codex 5h/weekly reset timestamps and `agy` ISO-8601 reset timestamps strictly use
//!   `crate::platform_open::{unix_secs_to_local_ymd_hms, local_now_ymd_hms}` (zero extra crates).
//! - Subscribes strictly via `select_composer_usage_metrics` & `select_composer_long_session`
//!   (zero per-token streaming subscriptions).

use std::rc::Rc;

use nsh_core::prelude::*;
use workbench_core::command::UiCommand;
use workbench_core::model::{
    AgyQuotaSnapshot, CodexRateLimitWindow, CodexRateLimitsSnapshot, HarnessKind, LongSessionPhase,
    QuotaBucket, QuotaPeriodKind, SessionUsageSnapshot, format_compact_tokens, format_cost_micros,
    format_duration_ms, format_permille_percent, format_speed_x10,
};
use workbench_core::theme::SignalPriority;

use crate::contracts::{FeatureCtx, UiIntent};
use crate::platform_open::{LocalDateTime, local_now_ymd_hms, unix_secs_to_local_ymd_hms};
use crate::store::{
    ComposerLongSessionSnapshot, ComposerUsageMetricsSnapshot, select_composer_long_session,
    select_composer_usage_metrics,
};
use crate::theme::NshTheme;

use super::popovers::{
    ComposerPopoverKind, clamp_composer_popover_list_max_height, close_composer_popover,
    toggle_composer_popover,
};
use super::state::ComposerRuntime;

/// Vertical height (DIP) of the integrated composer bottom metrics bar (`WO-104`).
pub const COMPOSER_USAGE_BAR_HEIGHT: f32 = 40.0;

/// Which session-bottom detail popover is currently open.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UsagePopoverKind {
    Quota,
    Context,
    LongSessionHelp,
}

/// Visual tone for one compact metric segment.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UsageMetricTone {
    Faint,
    Muted,
    Caution,
    Danger,
}

/// One labeled item on the compact session-bottom status bar.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UsageStripItem {
    pub id: &'static str,
    pub text: String,
    pub tone: UsageMetricTone,
}

/// Local usage cost & token aggregate observed inside one quota window (`WO-101`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct QuotaWindowUsageSample {
    pub cost_micros: u64,
    pub tokens: u64,
}

impl QuotaWindowUsageSample {
    pub fn cost_usd(self) -> f64 {
        (self.cost_micros as f64) / 1_000_000.0
    }
}

/// Model family filter applied when aggregating local spend for one quota card (`WO-101`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum QuotaModelFamily {
    All,
    Gemini,
    ClaudeAndGpt,
    ClaudeOnly,
    GptOnly,
}

impl QuotaModelFamily {
    pub fn from_group_name(group_name: Option<&str>) -> Self {
        let Some(raw) = group_name.map(str::trim).filter(|s| !s.is_empty()) else {
            return Self::All;
        };
        let lower = raw.to_ascii_lowercase();
        let has_gemini = lower.contains("gemini");
        let has_claude = lower.contains("claude");
        let has_gpt = lower.contains("gpt");
        match (has_gemini, has_claude, has_gpt) {
            (true, false, false) => Self::Gemini,
            (false, true, true) => Self::ClaudeAndGpt,
            (false, true, false) => Self::ClaudeOnly,
            (false, false, true) => Self::GptOnly,
            _ => Self::All,
        }
    }

    pub fn matches_model(self, model: &str) -> bool {
        let lower = model.trim().to_ascii_lowercase();
        match self {
            Self::All => true,
            Self::Gemini => lower.contains("gemini"),
            Self::ClaudeAndGpt => {
                lower.contains("claude")
                    || lower.contains("gpt")
                    || is_openai_o_series_model(&lower)
            }
            Self::ClaudeOnly => lower.contains("claude"),
            Self::GptOnly => lower.contains("gpt") || is_openai_o_series_model(&lower),
        }
    }
}

fn is_openai_o_series_model(lower: &str) -> bool {
    lower
        .split(|c: char| !c.is_ascii_alphanumeric())
        .any(|tok| matches!(tok, "o1" | "o3" | "o4"))
}

/// Query descriptor for computing local window spend for a single quota card (`WO-101`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QuotaBackcalcWindowSpec {
    pub cache_key: String,
    pub harness: HarnessKind,
    pub model_family: QuotaModelFamily,
    pub start_ms: i64,
    pub end_ms: i64,
}

/// Pure back-calculated dollar estimate for a quota window (`WO-101`, shared with `215`).
#[derive(Debug, Clone, PartialEq)]
pub struct QuotaBackcalcEstimate {
    pub window_cost_usd: f64,
    pub window_tokens: u64,
    pub used_pct: f64,
    pub remaining_pct: f64,
    pub estimated_total_usd: f64,
    pub estimated_remaining_usd: f64,
    pub short_label: String,
    pub tooltip_text: String,
}

fn format_backcalc_usd(usd: f64) -> String {
    let clamped = usd.max(0.0);
    if clamped < 0.005 {
        "$0".to_owned()
    } else if clamped >= 100.0 {
        format!("${clamped:.0}")
    } else if clamped >= 1.0 {
        format!("${clamped:.1}")
    } else {
        format!("${clamped:.2}")
    }
}

/// Shared pure quota dollar estimator reused by `208` (`usage_bar`) and `215` (`settings_extra`).
///
/// Estimates remaining & total dollar value for one quota window from local spend and reported
/// percentage utilization. Returns `None` when `used_pct < 1.0`, `window_cost_usd < 0.01`, or
/// any input is non-finite so the UI displays the honest fallback `"反推待采样"`.
pub fn estimate_quota(
    used_pct: f64,
    remaining_pct: f64,
    window_cost_usd: f64,
    window_tokens: u64,
) -> Option<QuotaBackcalcEstimate> {
    if !used_pct.is_finite()
        || !remaining_pct.is_finite()
        || !window_cost_usd.is_finite()
        || used_pct < 1.0
        || window_cost_usd < 0.01
    {
        return None;
    }
    let used_clamped = used_pct.clamp(1.0, 100.0);
    let rem_clamped = remaining_pct.clamp(0.0, 100.0);
    let estimated_total_usd = window_cost_usd / (used_clamped / 100.0);
    let estimated_remaining_usd = (estimated_total_usd * (rem_clamped / 100.0)).max(0.0);

    let rem_str = format_backcalc_usd(estimated_remaining_usd);
    let total_str = format_backcalc_usd(estimated_total_usd);
    let short_label = format!("约剩 {rem_str} / 总 {total_str}");

    let used_display = used_clamped.round() as u32;
    let tokens_part = if window_tokens > 0 {
        format!("（{} tok）", format_compact_tokens(window_tokens))
    } else {
        String::new()
    };
    let tooltip_text = format!(
        "本窗口本地已耗 ${window_cost_usd:.2}{tokens_part}，按已用 {used_display}% 反推窗口总额约 {total_str}（仅供参考）"
    );

    Some(QuotaBackcalcEstimate {
        window_cost_usd,
        window_tokens,
        used_pct: used_clamped,
        remaining_pct: rem_clamped,
        estimated_total_usd,
        estimated_remaining_usd,
        short_label,
        tooltip_text,
    })
}

/// Compatibility alias matching `crates/app/src/composer/usage_bar.rs::estimate_quota_backcalc`.
pub fn estimate_quota_backcalc(
    used_pct: f64,
    remaining_pct: f64,
    window_cost_usd: f64,
    window_tokens: u64,
) -> Option<QuotaBackcalcEstimate> {
    estimate_quota(used_pct, remaining_pct, window_cost_usd, window_tokens)
}

/// Normalizes Unix epoch seconds or milliseconds into Unix epoch seconds.
pub fn normalize_unix_epoch_secs(raw: i64) -> Option<i64> {
    if raw <= 0 {
        return None;
    }
    if raw >= 10_000_000_000 {
        Some(raw.div_euclid(1000))
    } else {
        Some(raw)
    }
}

/// Formats a compact remaining duration (`<1m`, `42m`, `3h 15m`, `2d 4h`).
pub fn format_quota_countdown(secs: u64) -> String {
    if secs < 60 {
        return "<1m".to_owned();
    }
    let mins = secs.saturating_add(30) / 60;
    let hours = mins / 60;
    match (hours, mins % 60) {
        (0, _) => format!("{mins}m"),
        (24.., _) if hours.is_multiple_of(24) => format!("{}d", hours / 24),
        (24.., _) => format!("{}d {}h", hours / 24, hours % 24),
        (_, 0) => format!("{hours}h"),
        (_, m) => format!("{hours}h {m}m"),
    }
}

/// Formats a Unix epoch timestamp (seconds or milliseconds) as local clock time + countdown
/// using `crate::platform_open::unix_secs_to_local_ymd_hms` and `local_now_ymd_hms`.
pub fn format_codex_reset_local_time(resets_at_raw: Option<i64>, now_unix_secs: i64) -> String {
    let Some(reset_secs) = resets_at_raw.and_then(normalize_unix_epoch_secs) else {
        return "重置时间未知".to_owned();
    };
    let Some(local_dt) = unix_secs_to_local_ymd_hms(reset_secs) else {
        return "重置时间未知".to_owned();
    };
    let today = local_now_ymd_hms();
    format_local_reset_with_today(local_dt, today, reset_secs, now_unix_secs)
}

/// Pure testable formatting combining a resolved [`LocalDateTime`] with `today` and countdown.
pub fn format_local_reset_with_today(
    target: LocalDateTime,
    today: LocalDateTime,
    target_unix_secs: i64,
    now_unix_secs: i64,
) -> String {
    let clock =
        if target.year == today.year && target.month == today.month && target.day == today.day {
            format!("{:02}:{:02}", target.hour, target.minute)
        } else {
            format!(
                "{:02}-{:02} {:02}:{:02}",
                target.month, target.day, target.hour, target.minute
            )
        };
    if target_unix_secs <= now_unix_secs {
        format!("已到期 ({clock})")
    } else {
        let rem = (target_unix_secs - now_unix_secs) as u64;
        format!("{} 后重置 ({clock})", format_quota_countdown(rem))
    }
}

/// Parses an RFC 3339 / ISO-8601 UTC timestamp (`2026-12-25T18:30:00Z` or with offset) into Unix
/// epoch seconds and formats it in the host's local timezone via `unix_secs_to_local_ymd_hms`.
pub fn format_iso_reset_local_time(raw_iso: Option<&str>, now_unix_secs: i64) -> String {
    let Some(raw) = raw_iso.map(str::trim).filter(|s| !s.is_empty()) else {
        return "重置时间未知".to_owned();
    };
    let Some(secs) = parse_iso8601_utc_secs(raw) else {
        return "重置时间未知".to_owned();
    };
    format_codex_reset_local_time(Some(secs), now_unix_secs)
}

/// Minimal dependency-free RFC 3339 timestamp parser (`YYYY-MM-DDTHH:MM:SS[.frac](Z|±HH:MM)`).
pub fn parse_iso8601_utc_secs(raw: &str) -> Option<i64> {
    if !raw.is_ascii() || raw.len() < 20 {
        return None;
    }
    let bytes = raw.as_bytes();
    if bytes[4] != b'-'
        || bytes[7] != b'-'
        || bytes[10] != b'T'
        || bytes[13] != b':'
        || bytes[16] != b':'
    {
        return None;
    }
    let year: i64 = raw[0..4].parse().ok()?;
    let month: u32 = raw[5..7].parse().ok()?;
    let day: u32 = raw[8..10].parse().ok()?;
    let hour: u32 = raw[11..13].parse().ok()?;
    let min: u32 = raw[14..16].parse().ok()?;
    let sec: u32 = raw[17..19].parse().ok()?;
    if !(1..=12).contains(&month) || !(1..=31).contains(&day) || hour > 23 || min > 59 || sec > 59 {
        return None;
    }
    let mut zone = &raw[19..];
    if let Some(rest) = zone.strip_prefix('.') {
        let digits = rest.bytes().take_while(u8::is_ascii_digit).count();
        if digits == 0 {
            return None;
        }
        zone = &rest[digits..];
    }
    let tz_offset_secs: i64 = if zone == "Z" || zone == "z" {
        0
    } else if zone.len() == 6 && (zone.starts_with('+') || zone.starts_with('-')) {
        let sign = if zone.starts_with('+') { 1 } else { -1 };
        let zh: i64 = zone[1..3].parse().ok()?;
        let zm: i64 = zone[4..6].parse().ok()?;
        if zh > 23 || zm > 59 || zone.as_bytes()[3] != b':' {
            return None;
        }
        sign * (zh * 3600 + zm * 60)
    } else {
        return None;
    };

    let days = days_from_civil(year, month, day)?;
    let utc = days
        .checked_mul(86_400)?
        .checked_add(i64::from(hour) * 3600 + i64::from(min) * 60 + i64::from(sec))?
        .checked_sub(tz_offset_secs)?;
    Some(utc)
}

/// Howard Hinnant's civil-to-days algorithm (days since `1970-01-01`).
fn days_from_civil(year: i64, month: u32, day: u32) -> Option<i64> {
    let m = i64::from(month);
    let d = i64::from(day);
    let y = year - i64::from(m <= 2);
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let mp = if m > 2 { m - 3 } else { m + 9 };
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    Some(era * 146_097 + doe - 719_468)
}

/// Resolves `(used_tokens, window_tokens, permille)` truthfully from `ComposerUsageMetricsSnapshot`.
pub fn resolve_context_metrics(
    snap: &ComposerUsageMetricsSnapshot,
) -> (Option<u64>, Option<u64>, Option<u16>) {
    let usage = snap.usage.as_ref();
    let used = usage
        .and_then(|u| u.context_used_tokens)
        .or(snap.turn_metrics.context_used_tokens);
    let window = usage
        .and_then(|u| u.context_window_tokens)
        .or(snap.turn_metrics.context_window_tokens)
        .filter(|&w| w > 0);
    let permille = usage
        .and_then(|u| u.context_usage_permille)
        .or_else(|| match (used, window) {
            (Some(u), Some(w)) => SessionUsageSnapshot::ratio_permille(u, w),
            _ => None,
        });
    (used, window, permille)
}

/// Returns whether the quota capsule & popover should be interactive for `snap`.
pub fn supports_quota_popover(snap: &ComposerUsageMetricsSnapshot) -> bool {
    if snap.is_remote {
        return false;
    }
    match snap.harness {
        HarnessKind::Agy => true,
        HarnessKind::Codex => snap
            .codex_rate_limits
            .as_ref()
            .is_some_and(|c| !c.is_empty()),
        HarnessKind::Pi => false,
    }
}

/// Formats the compact quota capsule label shown on the bottom strip.
pub fn format_quota_strip_label(
    snap: &ComposerUsageMetricsSnapshot,
) -> Option<(String, UsageMetricTone)> {
    if snap.is_remote {
        return None;
    }
    match snap.harness {
        HarnessKind::Agy => {
            if snap.agy_quota_refreshing {
                return Some(("额度 刷新中…".to_owned(), UsageMetricTone::Muted));
            }
            if let Some(ref quota) = snap.agy_quota
                && let Some(bucket) = quota.leading_bucket_for_model(snap.model_id.as_deref())
            {
                let rem = format_permille_percent(bucket.remaining_permille);
                let tone = if bucket.remaining_percent <= 10 {
                    UsageMetricTone::Danger
                } else if bucket.remaining_percent <= 25 {
                    UsageMetricTone::Caution
                } else {
                    UsageMetricTone::Muted
                };
                return Some((format!("额度 {rem}"), tone));
            }
            if snap.agy_quota_error.is_some() {
                return Some(("额度 不可用".to_owned(), UsageMetricTone::Caution));
            }
            Some(("额度 —".to_owned(), UsageMetricTone::Faint))
        }
        HarnessKind::Codex => {
            let limits = snap.codex_rate_limits.as_ref()?;
            if limits.is_empty() {
                return None;
            }
            let primary_rem = limits
                .primary
                .as_ref()
                .and_then(|w| w.used_percent)
                .map(|u| 100u8.saturating_sub(u.min(100)));
            let secondary_rem = limits
                .secondary
                .as_ref()
                .and_then(|w| w.used_percent)
                .map(|u| 100u8.saturating_sub(u.min(100)));
            let label = match (primary_rem, secondary_rem) {
                (Some(p), Some(s)) => format!("5h {p}% · 周 {s}%"),
                (Some(p), None) => format!("5h 剩 {p}%"),
                (None, Some(s)) => format!("周 剩 {s}%"),
                (None, None) => "额度 —".to_owned(),
            };
            let min_rem = primary_rem
                .into_iter()
                .chain(secondary_rem)
                .min()
                .unwrap_or(100);
            let tone = if min_rem <= 10 {
                UsageMetricTone::Danger
            } else if min_rem <= 25 {
                UsageMetricTone::Caution
            } else {
                UsageMetricTone::Muted
            };
            Some((label, tone))
        }
        HarnessKind::Pi => None,
    }
}

/// Concise status text for the per-thread long-session auto-maintenance capsule.
pub fn long_session_status_label(snap: &ComposerLongSessionSnapshot) -> &'static str {
    if !snap.enabled {
        return "未开";
    }
    match snap.phase {
        LongSessionPhase::Draining { .. } => "排空中",
        LongSessionPhase::Compacting { .. } => "压缩中",
        LongSessionPhase::Normal | LongSessionPhase::ReadyForSeamlessRelay { .. } => "已开",
    }
}

/// Renders the session-bottom usage/context/long-session metrics strip (`>= 15px` UI floor).
pub fn render_composer_usage_bar(
    cx: &FeatureCtx,
    runtime: &Rc<ComposerRuntime>,
    theme: &NshTheme,
) -> AnyElement {
    let usage_snap = select_composer_usage_metrics(&cx.store);
    let long_snap = select_composer_long_session(&cx.store);
    let ui_font = px(theme.typo.ui_sm_size.max(15.));
    let hover_bg = theme.hover;

    let (ctx_used, ctx_win, ctx_permille) = resolve_context_metrics(&usage_snap);
    let ctx_label = match (ctx_used, ctx_win, ctx_permille) {
        (Some(u), Some(w), Some(pm)) => format!(
            "上下文 {} / {} ({})",
            format_compact_tokens(u),
            format_compact_tokens(w),
            format_permille_percent(pm)
        ),
        (Some(u), _, _) => format!("上下文 {}", format_compact_tokens(u)),
        _ => "上下文 —".to_owned(),
    };
    let ctx_pct = ctx_permille.map(|pm| (f32::from(pm) / 10.0).clamp(0.0, 100.0));

    let cost_label = usage_snap
        .usage
        .as_ref()
        .and_then(|u| {
            u.estimated_cost_micros
                .map(|m| format_cost_micros(m, !u.unpriced_models.is_empty()))
        })
        .unwrap_or_else(|| "—".to_owned());

    let quota_segment = format_quota_strip_label(&usage_snap).map(|(label, tone)| {
        let store_q = Rc::clone(&cx.store);
        let rt_q = Rc::clone(runtime);
        let color = tone_color(theme, tone);
        view()
            .test_id("usage-strip-quota-trigger")
            .h(px(28.))
            .px(px(8.))
            .rounded(theme.r_chip)
            .cursor_pointer()
            .hover(move |s| s.bg(hover_bg))
            .flex()
            .items_center()
            .on_press(move || {
                let _ = toggle_composer_popover(
                    &store_q,
                    &rt_q,
                    ComposerPopoverKind::Usage(UsagePopoverKind::Quota),
                );
            })
            .child(
                text(SharedString::from(label))
                    .text_size(ui_font)
                    .text_color(color),
            )
    });

    let store_ctx = Rc::clone(&cx.store);
    let rt_ctx = Rc::clone(runtime);
    let ctx_bar_color = match ctx_permille {
        Some(pm) if pm >= 850 => theme.bad,
        Some(pm) if pm >= 650 => theme.caution,
        _ => theme.brand,
    };

    let show_long_session = !usage_snap.is_remote
        && long_snap
            .thread_id
            .as_deref()
            .is_some_and(|id| !id.trim().is_empty());

    let long_session_controls = show_long_session.then(|| {
        let tid = long_snap.thread_id.clone().unwrap_or_default();
        let next_enabled = !long_snap.enabled;
        let cx_toggle = cx.clone();
        let store_help = Rc::clone(&cx.store);
        let rt_help = Rc::clone(runtime);
        let status = long_session_status_label(&long_snap);
        let is_maint = long_snap.enabled
            && matches!(
                long_snap.phase,
                LongSessionPhase::Draining { .. } | LongSessionPhase::Compacting { .. }
            );
        let sig = if is_maint {
            theme.signal(SignalPriority::Running)
        } else if long_snap.enabled {
            theme.signal(SignalPriority::Success)
        } else {
            theme.signal(SignalPriority::Idle)
        };

        view()
            .test_id("usage-strip-long-session")
            .flex()
            .flex_row()
            .items_center()
            .gap(px(4.))
            .child(
                view()
                    .test_id("btn-toggle-long-session")
                    .h(px(28.))
                    .px(px(8.))
                    .rounded(theme.r_chip)
                    .bg(sig.bg)
                    .border_1()
                    .border_color(sig.border)
                    .cursor_pointer()
                    .flex()
                    .items_center()
                    .on_press(move || {
                        cx_toggle.dispatch(UiIntent::DispatchCore(Box::new(
                            UiCommand::SetThreadLongSessionEnabled {
                                thread_id: tid.clone(),
                                enabled: next_enabled,
                            },
                        )));
                    })
                    .child(
                        text(SharedString::from(format!("长会话·{status}")))
                            .text_size(ui_font)
                            .text_color(sig.ink),
                    ),
            )
            .child(
                view()
                    .test_id("btn-long-session-help")
                    .w(px(28.))
                    .h(px(28.))
                    .rounded(theme.r_chip)
                    .border_1()
                    .border_color(theme.line)
                    .cursor_pointer()
                    .hover(move |s| s.bg(hover_bg))
                    .flex()
                    .items_center()
                    .justify_center()
                    .on_press(move || {
                        let _ = toggle_composer_popover(
                            &store_help,
                            &rt_help,
                            ComposerPopoverKind::Usage(UsagePopoverKind::LongSessionHelp),
                        );
                    })
                    .child(text("?").text_size(ui_font).text_color(theme.text_muted)),
            )
    });

    view()
        .test_id("composer-usage-bar")
        .w_full()
        .h(px(COMPOSER_USAGE_BAR_HEIGHT))
        .px(px(12.))
        .border_t_1()
        .border_color(theme.line)
        .flex()
        .flex_row()
        .items_center()
        .justify_between()
        .gap(px(8.))
        .child(
            view()
                .flex()
                .flex_row()
                .items_center()
                .gap(px(8.))
                .when_some(quota_segment, |row, el| row.child(el))
                .child(
                    view()
                        .test_id("usage-strip-context-trigger")
                        .h(px(28.))
                        .px(px(8.))
                        .rounded(theme.r_chip)
                        .cursor_pointer()
                        .hover(move |s| s.bg(hover_bg))
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(6.))
                        .on_press(move || {
                            let _ = toggle_composer_popover(
                                &store_ctx,
                                &rt_ctx,
                                ComposerPopoverKind::Usage(UsagePopoverKind::Context),
                            );
                        })
                        .child(
                            text(SharedString::from(ctx_label))
                                .text_size(ui_font)
                                .text_color(theme.text_muted),
                        )
                        .when_some(ctx_pct, |r, pct| {
                            r.child(
                                view()
                                    .w(px(48.))
                                    .h(px(6.))
                                    .rounded(px(3.))
                                    .bg(theme.inset)
                                    .overflow_hidden()
                                    .child(
                                        view()
                                            .h_full()
                                            .w(px(48.0 * (pct / 100.0)))
                                            .bg(ctx_bar_color),
                                    ),
                            )
                        }),
                )
                .child(
                    text(SharedString::from(format!("费用 {cost_label}")))
                        .text_size(ui_font)
                        .text_color(theme.text_faint),
                ),
        )
        .when_some(long_session_controls, |row, el| row.child(el))
        .into_element()
}

/// Renders the expanded usage detail popover (`Quota` / `Context` / `LongSessionHelp`) when active.
pub fn render_usage_detail_popover(
    cx: &FeatureCtx,
    runtime: &Rc<ComposerRuntime>,
    theme: &NshTheme,
    viewport_height: f32,
    is_empty_centered: bool,
) -> Option<AnyElement> {
    let ComposerPopoverKind::Usage(kind) = runtime.state.borrow().open_popover? else {
        return None;
    };
    let usage_snap = select_composer_usage_metrics(&cx.store);
    let long_snap = select_composer_long_session(&cx.store);
    if kind == UsagePopoverKind::Quota && !supports_quota_popover(&usage_snap) {
        return None;
    }

    let ui_font = px(theme.typo.ui_sm_size.max(15.));
    let store_close = Rc::clone(&cx.store);
    let rt_close = Rc::clone(runtime);

    let title = match (kind, usage_snap.harness) {
        (UsagePopoverKind::Quota, HarnessKind::Agy) => "账户额度（agy）",
        (UsagePopoverKind::Quota, HarnessKind::Codex) => "账户额度（Codex）",
        (UsagePopoverKind::Quota, HarnessKind::Pi) => "账户额度（Pi）",
        (UsagePopoverKind::Context, _) => "上下文与会话明细",
        (UsagePopoverKind::LongSessionHelp, _) => "超长会话自动保养说明",
    };

    let content = match kind {
        UsagePopoverKind::Quota => render_quota_popover_content(cx, theme, &usage_snap),
        UsagePopoverKind::Context => render_context_popover_content(theme, &usage_snap),
        UsagePopoverKind::LongSessionHelp => render_long_session_help_content(theme, &long_snap),
    };

    Some(
        view()
            .test_id("composer-usage-popover")
            .w_full()
            .max_w(px(480.))
            .mb(px(8.))
            .rounded(theme.r_shell)
            .bg(theme.floating)
            .border_1()
            .border_color(theme.line_strong)
            .shadow(theme.sh_floating.clone())
            .overflow_hidden()
            .flex()
            .flex_col()
            .child(
                view()
                    .px(px(12.))
                    .py(px(8.))
                    .border_b_1()
                    .border_color(theme.line)
                    .flex()
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .child(
                        text(title)
                            .text_size(ui_font)
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(theme.text),
                    )
                    .child(
                        view()
                            .px(px(8.))
                            .h(px(28.))
                            .rounded(theme.r_control)
                            .bg(theme.inset)
                            .cursor_pointer()
                            .flex()
                            .items_center()
                            .on_press(move || {
                                let _ = close_composer_popover(&store_close, &rt_close);
                            })
                            .child(text("关闭").text_size(ui_font).text_color(theme.text_muted)),
                    ),
            )
            .child(
                scroll()
                    .max_h(px(clamp_composer_popover_list_max_height(
                        340.0,
                        viewport_height,
                        is_empty_centered,
                    )))
                    .w_full()
                    .child(content),
            )
            .into_element(),
    )
}

fn render_quota_popover_content(
    cx: &FeatureCtx,
    theme: &NshTheme,
    snap: &ComposerUsageMetricsSnapshot,
) -> AnyElement {
    let ui_font = px(theme.typo.ui_sm_size.max(15.));
    let now_secs = workbench_core::store::unix_epoch_ms() / 1000;
    let mut col = view().p(px(12.)).flex().flex_col().gap(px(10.));

    match snap.harness {
        HarnessKind::Codex => {
            if let Some(ref limits) = snap.codex_rate_limits {
                if let Some(ref primary) = limits.primary {
                    col = col.child(render_codex_window_card(
                        theme,
                        "5 小时窗口",
                        primary,
                        now_secs,
                    ));
                }
                if let Some(ref secondary) = limits.secondary {
                    col = col.child(render_codex_window_card(
                        theme,
                        "周限额窗口",
                        secondary,
                        now_secs,
                    ));
                }
            } else {
                col = col.child(
                    text("尚未收到 Codex 账户速率限制快照")
                        .text_size(ui_font)
                        .text_color(theme.text_muted),
                );
            }
        }
        HarnessKind::Agy => {
            let cx_ref = cx.clone();
            col = col.child(
                view()
                    .flex()
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .child(
                        text(if snap.agy_quota_refreshing {
                            "正在刷新 agy 配额…"
                        } else {
                            "agy 模型组配额"
                        })
                        .text_size(ui_font)
                        .text_color(theme.text_muted),
                    )
                    .child(
                        view()
                            .test_id("btn-refresh-agy-quota")
                            .px(px(10.))
                            .h(px(30.))
                            .rounded(theme.r_control)
                            .bg(theme.inset)
                            .border_1()
                            .border_color(theme.line)
                            .cursor_pointer()
                            .flex()
                            .items_center()
                            .on_press(move || {
                                cx_ref.dispatch(UiIntent::DispatchCore(Box::new(
                                    UiCommand::RefreshAgyQuota { force: true },
                                )));
                            })
                            .child(text("刷新额度").text_size(ui_font).text_color(theme.text)),
                    ),
            );
            if let Some(ref err) = snap.agy_quota_error {
                col = col.child(
                    text(SharedString::from(err.clone()))
                        .text_size(ui_font)
                        .text_color(theme.bad_ink),
                );
            }
            if let Some(ref quota) = snap.agy_quota {
                col = render_agy_quota_cards(col, theme, quota, snap.model_id.as_deref(), now_secs);
            }
        }
        HarnessKind::Pi => {}
    }

    col.into_element()
}

fn render_codex_window_card(
    theme: &NshTheme,
    title: &str,
    window: &CodexRateLimitWindow,
    now_secs: i64,
) -> AnyElement {
    let ui_font = px(theme.typo.ui_sm_size.max(15.));
    // P2-7: NEVER fabricate 0% used / 100% remaining when `used_percent` is unmeasured (`None`).
    let rem_opt = window
        .used_percent
        .map(|u| 100u8.saturating_sub(u.min(100)));
    let rem_label = match rem_opt {
        Some(rem) => format!("剩余 {rem}%"),
        None => "剩余 —".to_owned(),
    };
    let reset_text = format_codex_reset_local_time(window.resets_at, now_secs);

    view()
        .p(px(10.))
        .rounded(theme.r_control)
        .bg(theme.inset)
        .border_1()
        .border_color(theme.line)
        .flex()
        .flex_col()
        .gap(px(6.))
        .child(
            view()
                .flex()
                .flex_row()
                .justify_between()
                .child(
                    text(SharedString::from(title.to_owned()))
                        .text_size(ui_font)
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(theme.text),
                )
                .child(
                    text(SharedString::from(rem_label))
                        .text_size(ui_font)
                        .text_color(if rem_opt.is_some() {
                            theme.text
                        } else {
                            theme.text_muted
                        }),
                ),
        )
        .when_some(rem_opt, |card, rem| {
            let bar_color = if rem <= 10 {
                theme.bad
            } else if rem <= 25 {
                theme.caution
            } else {
                theme.good
            };
            card.child(
                view()
                    .w_full()
                    .h(px(6.))
                    .rounded(px(3.))
                    .bg(theme.panel)
                    .overflow_hidden()
                    .child(
                        view()
                            .h_full()
                            .w(relative((f32::from(rem) / 100.0).clamp(0.0, 1.0)))
                            .bg(bar_color),
                    ),
            )
        })
        .child(
            text(SharedString::from(reset_text))
                .text_size(ui_font)
                .text_color(theme.text_muted),
        )
        .into_element()
}

fn render_agy_quota_cards(
    mut col: View,
    theme: &NshTheme,
    quota: &AgyQuotaSnapshot,
    model_id: Option<&str>,
    now_secs: i64,
) -> View {
    let ui_font = px(theme.typo.ui_sm_size.max(15.));
    for bucket in quota.ordered_buckets_for_model(model_id) {
        col = col.child(render_agy_bucket_card(theme, bucket, now_secs, ui_font));
    }
    col
}

fn render_agy_bucket_card(
    theme: &NshTheme,
    bucket: &QuotaBucket,
    now_secs: i64,
    ui_font: Points,
) -> AnyElement {
    let group = bucket
        .localized_group_name()
        .unwrap_or_else(|| "默认模型组".to_owned());
    let win = bucket.window_display_label();
    let rem_pct = f32::from(bucket.remaining_permille) / 10.0;
    let reset_text = format_iso_reset_local_time(bucket.reset_time.as_deref(), now_secs);
    let bar_color = if bucket.remaining_percent <= 10 {
        theme.bad
    } else if bucket.remaining_percent <= 25 {
        theme.caution
    } else {
        theme.good
    };

    view()
        .p(px(10.))
        .rounded(theme.r_control)
        .bg(theme.inset)
        .border_1()
        .border_color(theme.line)
        .flex()
        .flex_col()
        .gap(px(6.))
        .child(
            view()
                .flex()
                .flex_row()
                .justify_between()
                .child(
                    text(SharedString::from(format!("{group} · {win}")))
                        .text_size(ui_font)
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(theme.text),
                )
                .child(
                    text(SharedString::from(format_permille_percent(
                        bucket.remaining_permille,
                    )))
                    .text_size(ui_font)
                    .text_color(theme.text),
                ),
        )
        .child(
            view()
                .w_full()
                .h(px(6.))
                .rounded(px(3.))
                .bg(theme.panel)
                .overflow_hidden()
                .child(
                    view()
                        .h_full()
                        .w(relative((rem_pct / 100.0).clamp(0.0, 1.0)))
                        .bg(bar_color),
                ),
        )
        .child(
            text(SharedString::from(reset_text))
                .text_size(ui_font)
                .text_color(theme.text_muted),
        )
        .into_element()
}

fn render_context_popover_content(
    theme: &NshTheme,
    snap: &ComposerUsageMetricsSnapshot,
) -> AnyElement {
    let ui_font = px(theme.typo.ui_sm_size.max(15.));
    let (used, win, pm) = resolve_context_metrics(snap);
    let usage = snap.usage.as_ref();

    let ctx_val = match (used, win, pm) {
        (Some(u), Some(w), Some(p)) => format!(
            "{} / {} ({})",
            format_compact_tokens(u),
            format_compact_tokens(w),
            format_permille_percent(p)
        ),
        (Some(u), _, _) => format_compact_tokens(u),
        _ => "未知".to_owned(),
    };
    let ttft_val = usage
        .and_then(SessionUsageSnapshot::effective_ttft_ms)
        .map(format_duration_ms)
        .unwrap_or_else(|| "未知".to_owned());
    let speed_val = usage
        .and_then(SessionUsageSnapshot::effective_speed_x10)
        .map(format_speed_x10)
        .unwrap_or_else(|| "未知".to_owned());
    let cache_val = usage
        .and_then(SessionUsageSnapshot::effective_cache_hit_permille)
        .map(format_permille_percent)
        .unwrap_or_else(|| "未知".to_owned());
    let cost_val = usage
        .and_then(|u| {
            u.estimated_cost_micros
                .map(|m| format_cost_micros(m, !u.unpriced_models.is_empty()))
        })
        .unwrap_or_else(|| "未知".to_owned());

    view()
        .p(px(12.))
        .flex()
        .flex_col()
        .gap(px(8.))
        .child(metric_kv_row(theme, ui_font, "上下文占用", &ctx_val))
        .child(metric_kv_row(theme, ui_font, "首字延迟 (TTFT)", &ttft_val))
        .child(metric_kv_row(theme, ui_font, "生成速度", &speed_val))
        .child(metric_kv_row(theme, ui_font, "缓存命中率", &cache_val))
        .child(metric_kv_row(theme, ui_font, "费用估算", &cost_val))
        .into_element()
}

fn render_long_session_help_content(
    theme: &NshTheme,
    snap: &ComposerLongSessionSnapshot,
) -> AnyElement {
    let ui_font = px(theme.typo.ui_sm_size.max(15.));
    view()
        .p(px(12.))
        .flex()
        .flex_col()
        .gap(px(8.))
        .child(
            text("仅作用于当前本地会话：当上下文达到安全阈值时自动排空、压缩并无缝续接。")
                .text_size(ui_font)
                .text_color(theme.text),
        )
        .child(metric_kv_row(
            theme,
            ui_font,
            "当前状态",
            long_session_status_label(snap),
        ))
        .child(metric_kv_row(
            theme,
            ui_font,
            "触发压缩阈值",
            &format_permille_percent(snap.policy.compact_threshold_permille),
        ))
        .into_element()
}

fn metric_kv_row(theme: &NshTheme, ui_font: Points, label: &str, value: &str) -> AnyElement {
    view()
        .flex()
        .flex_row()
        .items_center()
        .justify_between()
        .gap(px(12.))
        .child(
            text(SharedString::from(label.to_owned()))
                .text_size(ui_font)
                .text_color(theme.text_muted),
        )
        .child(
            text(SharedString::from(value.to_owned()))
                .text_size(ui_font)
                .font_weight(FontWeight::MEDIUM)
                .text_color(theme.text),
        )
        .into_element()
}

fn tone_color(theme: &NshTheme, tone: UsageMetricTone) -> Hsla {
    match tone {
        UsageMetricTone::Faint => theme.text_faint,
        UsageMetricTone::Muted => theme.text_muted,
        UsageMetricTone::Caution => theme.caution_ink,
        UsageMetricTone::Danger => theme.bad_ink,
    }
}

/// Builds background analytics specs for an [`AgyQuotaSnapshot`] (helper reusable by `215`).
pub fn build_agy_quota_backcalc_specs(
    snapshot: &AgyQuotaSnapshot,
    now_ms: i64,
) -> Vec<QuotaBackcalcWindowSpec> {
    snapshot
        .buckets
        .iter()
        .map(|bucket| {
            let duration_ms = match bucket.period {
                QuotaPeriodKind::FiveHour => 5 * 3_600_000,
                QuotaPeriodKind::Weekly => 7 * 86_400_000,
                QuotaPeriodKind::Unknown => 5 * 3_600_000,
            };
            let reset_ms = bucket
                .reset_time
                .as_deref()
                .and_then(parse_iso8601_utc_secs)
                .map(|s| s.saturating_mul(1000));
            let start_ms = reset_ms
                .map(|r| r.saturating_sub(duration_ms))
                .filter(|&cand| cand < now_ms)
                .unwrap_or_else(|| now_ms.saturating_sub(duration_ms));
            QuotaBackcalcWindowSpec {
                cache_key: format!("agy:{}:{}:{}", bucket.group_order, bucket.id, bucket.window),
                harness: HarnessKind::Agy,
                model_family: QuotaModelFamily::from_group_name(bucket.group_name.as_deref()),
                start_ms,
                end_ms: now_ms.max(start_ms).saturating_add(1),
            }
        })
        .collect()
}

/// Builds background analytics specs for a [`CodexRateLimitsSnapshot`] (helper reusable by `215`).
pub fn build_codex_quota_backcalc_specs(
    snapshot: &CodexRateLimitsSnapshot,
    now_ms: i64,
) -> Vec<QuotaBackcalcWindowSpec> {
    let mut specs = Vec::with_capacity(2);
    for (role, window, fallback_ms) in [
        ("primary", snapshot.primary.as_ref(), 5 * 3_600_000_i64),
        ("secondary", snapshot.secondary.as_ref(), 7 * 86_400_000_i64),
    ] {
        let Some(win) = window else {
            continue;
        };
        let duration_ms = win
            .window_duration_mins
            .filter(|&m| m > 0)
            .and_then(|m| i64::try_from(m).ok())
            .map(|mins| mins.saturating_mul(60_000))
            .unwrap_or(fallback_ms);
        let reset_ms = win
            .resets_at
            .and_then(normalize_unix_epoch_secs)
            .map(|s| s.saturating_mul(1000));
        let start_ms = reset_ms
            .map(|r| r.saturating_sub(duration_ms))
            .filter(|&cand| cand < now_ms)
            .unwrap_or_else(|| now_ms.saturating_sub(duration_ms));
        specs.push(QuotaBackcalcWindowSpec {
            cache_key: format!("codex:{role}"),
            harness: HarnessKind::Codex,
            model_family: QuotaModelFamily::All,
            start_ms,
            end_ms: now_ms.max(start_ms).saturating_add(1),
        });
    }
    specs
}
