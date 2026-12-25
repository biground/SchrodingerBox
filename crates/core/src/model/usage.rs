//! Session usage metrics, agy quota snapshots, and cost breakdown domain models (GPUI-free).
//!
//! Aligned with antigravity quota projection, session usage metering, and truthful display
//! rules: any unmeasured field stays `None` and is never fabricated.

use std::time::Instant;

use serde::{Deserialize, Serialize};

/// Minimum forward shift in quota window reset timestamp (ms) treated as a new rolled-over window (`WO-152`).
pub const QUOTA_WINDOW_ROLLOVER_TOLERANCE_MS: i64 = 60_000;

/// Local usage cost & token aggregate observed inside one quota window (`WO-101`, `WO-152`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct QuotaWindowUsageSample {
    pub cost_micros: u64,
    pub tokens: u64,
    /// Target quota window reset timestamp (Unix ms) this sample belongs to, enabling window-aware
    /// merging and automatic reset when a 5h / weekly quota window rolls over (`WO-152`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reset_at_ms: Option<i64>,
}

impl QuotaWindowUsageSample {
    pub fn cost_usd(self) -> f64 {
        (self.cost_micros as f64) / 1_000_000.0
    }

    pub fn is_empty(self) -> bool {
        self.cost_micros == 0 && self.tokens == 0
    }

    /// Returns `true` when `new_reset_ms` advances beyond `old_reset_ms` by more than
    /// [`QUOTA_WINDOW_ROLLOVER_TOLERANCE_MS`], indicating a brand-new quota window.
    pub fn is_window_rolled_over(old_reset_ms: Option<i64>, new_reset_ms: Option<i64>) -> bool {
        matches!(
            (old_reset_ms, new_reset_ms),
            (Some(old_r), Some(new_r))
                if new_r > old_r.saturating_add(QUOTA_WINDOW_ROLLOVER_TOLERANCE_MS)
        )
    }

    /// Window-aware merge for a UI/local ledger query result against a previously cached sample:
    /// - If the quota window rolled over (`new_reset_ms > old_reset_ms + 60s`), discards the old
    ///   window's larger total and returns `Some(incoming)` when non-empty or `None` when empty.
    /// - If the previous cached sample lacked `reset_at_ms` while `incoming` belongs to a dated
    ///   window, adopts `incoming` rather than leaking an undated older max into the new window.
    /// - Within the same window, keeps `prev` when `incoming` is empty (`0 / 0`), otherwise takes
    ///   `max(prev, incoming)` so live turn deltas and ledger scans never regress.
    pub fn merge_local_query(prev: Option<Self>, incoming: Self) -> Option<Self> {
        match prev {
            Some(p) if !p.is_empty() => {
                if Self::is_window_rolled_over(p.reset_at_ms, incoming.reset_at_ms) {
                    return (!incoming.is_empty()).then_some(incoming);
                }
                if p.reset_at_ms.is_none() && incoming.reset_at_ms.is_some() {
                    return (!incoming.is_empty()).then_some(incoming);
                }
                if incoming.is_empty() {
                    Some(Self {
                        cost_micros: p.cost_micros,
                        tokens: p.tokens,
                        reset_at_ms: incoming.reset_at_ms.or(p.reset_at_ms),
                    })
                } else {
                    Some(Self {
                        cost_micros: p.cost_micros.max(incoming.cost_micros),
                        tokens: p.tokens.max(incoming.tokens),
                        reset_at_ms: incoming.reset_at_ms.or(p.reset_at_ms),
                    })
                }
            }
            _ => (!incoming.is_empty()).then_some(incoming),
        }
    }
}

/// Measured active LLM streaming generation window (`WO-152`), strictly excluding TTFT prefill
/// wait, tool execution, approval/user wait, compaction, and inter-request idle gaps.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct StreamGenerationWindow {
    /// Active LLM streaming output duration in milliseconds.
    pub duration_ms: u64,
    /// Whether reasoning/thought deltas were streamed during this window.
    pub has_reasoning_deltas: bool,
    /// Whether visible assistant text deltas were streamed during this window.
    pub has_text_deltas: bool,
}

impl StreamGenerationWindow {
    /// Matches numerator tokens to the observed streaming window:
    /// - When reasoning deltas were streamed (`has_reasoning_deltas`), `duration_ms` spans both
    ///   reasoning and visible text generation, so total generated `output_tokens` is exact.
    /// - When ONLY visible text deltas were streamed (`!has_reasoning_deltas && has_text_deltas`),
    ///   any `reasoning_output_tokens` were generated silently before the first visible delta
    ///   (excluded from `duration_ms`), so subtract them to avoid inflating TPS.
    /// - When no streaming deltas were observed at all, return `0` so no fabricated TPS is emitted.
    pub fn effective_output_tokens(
        self,
        total_output_tokens: u64,
        reasoning_output_tokens: Option<u64>,
    ) -> u64 {
        if self.duration_ms == 0 || total_output_tokens == 0 {
            return 0;
        }
        if self.has_reasoning_deltas {
            total_output_tokens
        } else if self.has_text_deltas {
            total_output_tokens.saturating_sub(reasoning_output_tokens.unwrap_or(0))
        } else {
            0
        }
    }
}

/// Pure, deterministic host-side LLM streaming generation meter (`WO-152`).
///
/// Accumulates only active streaming intervals between token deltas and pauses cleanly across
/// tool calls, user approval waits, context compaction, and inter-request prefill waits so
/// non-generation latency never pollutes TPS denominators.
#[derive(Debug, Clone, Default)]
pub struct StreamGenerationMeter {
    origin: Option<Instant>,
    active_segment_start_ms: Option<u64>,
    accumulated_ms: u64,
    has_reasoning_deltas: bool,
    has_text_deltas: bool,
}

impl StreamGenerationMeter {
    pub fn new() -> Self {
        Self::default()
    }

    fn elapsed_ms(&mut self, at: Instant) -> u64 {
        let origin = *self.origin.get_or_insert(at);
        at.saturating_duration_since(origin).as_millis() as u64
    }

    /// Records a visible assistant text delta at `at`, opening an active streaming segment if paused.
    pub fn on_text_delta(&mut self, at: Instant) {
        let ms = self.elapsed_ms(at);
        self.on_text_delta_ms(ms);
    }

    /// Records a reasoning/thought delta at `at`, opening an active streaming segment if paused.
    pub fn on_reasoning_delta(&mut self, at: Instant) {
        let ms = self.elapsed_ms(at);
        self.on_reasoning_delta_ms(ms);
    }

    /// Pauses active generation timing at `at` (idempotent when already paused).
    pub fn pause(&mut self, at: Instant) {
        if self.active_segment_start_ms.is_none() {
            return;
        }
        let ms = self.elapsed_ms(at);
        self.pause_ms(ms);
    }

    /// Finalizes the current request's active generation window at `at` and resets the per-request
    /// accumulator so subsequent LLM requests in a multi-step tool loop start cleanly from zero.
    pub fn take_window(&mut self, at: Instant) -> StreamGenerationWindow {
        let ms = self.elapsed_ms(at);
        self.take_window_ms(ms)
    }

    /// Non-destructive snapshot of the current active generation window up to `at`.
    pub fn snapshot_window(&self, at: Instant) -> StreamGenerationWindow {
        let now_ms = self
            .origin
            .map(|origin| at.saturating_duration_since(origin).as_millis() as u64)
            .unwrap_or(0);
        self.snapshot_window_ms(now_ms)
    }

    /// Resets all state cleanly for a brand-new turn.
    pub fn reset(&mut self) {
        *self = Self::default();
    }

    /// Deterministic millisecond-clock counterpart of [`Self::on_text_delta`].
    pub fn on_text_delta_ms(&mut self, at_ms: u64) {
        self.has_text_deltas = true;
        if self.active_segment_start_ms.is_none() {
            self.active_segment_start_ms = Some(at_ms);
        }
    }

    /// Deterministic millisecond-clock counterpart of [`Self::on_reasoning_delta`].
    pub fn on_reasoning_delta_ms(&mut self, at_ms: u64) {
        self.has_reasoning_deltas = true;
        if self.active_segment_start_ms.is_none() {
            self.active_segment_start_ms = Some(at_ms);
        }
    }

    /// Deterministic millisecond-clock counterpart of [`Self::pause`].
    pub fn pause_ms(&mut self, at_ms: u64) {
        if let Some(start) = self.active_segment_start_ms.take() {
            self.accumulated_ms = self.accumulated_ms.saturating_add(at_ms.saturating_sub(start));
        }
    }

    /// Deterministic millisecond-clock counterpart of [`Self::take_window`].
    pub fn take_window_ms(&mut self, at_ms: u64) -> StreamGenerationWindow {
        self.pause_ms(at_ms);
        let window = StreamGenerationWindow {
            duration_ms: self.accumulated_ms,
            has_reasoning_deltas: self.has_reasoning_deltas,
            has_text_deltas: self.has_text_deltas,
        };
        self.accumulated_ms = 0;
        self.has_reasoning_deltas = false;
        self.has_text_deltas = false;
        window
    }

    /// Deterministic millisecond-clock counterpart of [`Self::snapshot_window`].
    pub fn snapshot_window_ms(&self, at_ms: u64) -> StreamGenerationWindow {
        let open_ms = self
            .active_segment_start_ms
            .map_or(0, |start| at_ms.saturating_sub(start));
        StreamGenerationWindow {
            duration_ms: self.accumulated_ms.saturating_add(open_ms),
            has_reasoning_deltas: self.has_reasoning_deltas,
            has_text_deltas: self.has_text_deltas,
        }
    }
}

/// Billing/pricing provenance for [`SessionUsageSnapshot::estimated_cost_micros`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CostSource {
    /// Estimated from public per-million-token model prices (`models-dev.json` or built-in fallback).
    PublicPrice,
    /// Reported natively by the underlying Harness.
    Native,
}

impl CostSource {
    pub const fn label(self) -> &'static str {
        match self {
            Self::PublicPrice => "公开定价估算",
            Self::Native => "引擎原生计费",
        }
    }
}

/// Quota reset window cadence reported by `agy --print=/usage`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum QuotaPeriodKind {
    FiveHour,
    Weekly,
    Unknown,
}

impl QuotaPeriodKind {
    pub fn from_window(window: &str) -> Self {
        match window.trim().to_ascii_lowercase().as_str() {
            "5h" | "five_hour" | "5hour" => Self::FiveHour,
            "weekly" | "7d" | "week" => Self::Weekly,
            _ => Self::Unknown,
        }
    }

    pub const fn rank(self) -> u8 {
        match self {
            Self::FiveHour => 0,
            Self::Weekly => 1,
            Self::Unknown => 2,
        }
    }

    pub const fn short_label(self) -> &'static str {
        match self {
            Self::FiveHour => "5h",
            Self::Weekly => "周",
            Self::Unknown => "窗口",
        }
    }

    pub const fn display_label(self) -> &'static str {
        match self {
            Self::FiveHour => "5 小时窗口",
            Self::Weekly => "周窗口",
            Self::Unknown => "配额窗口",
        }
    }
}

/// One quota window bucket inside a model group returned by `agy --print=/usage`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct QuotaBucket {
    pub id: String,
    pub group_name: Option<String>,
    pub group_order: u16,
    pub window: String,
    pub period: QuotaPeriodKind,
    /// Remaining fraction scaled to `0..=1000` (tenths of a percent, e.g. `949` = `94.9%`).
    pub remaining_permille: u16,
    /// Used percentage (`0..=100`) derived from `remaining_fraction`.
    pub used_percent: u8,
    /// Remaining percentage (`0..=100`, equal to `100 - used_percent`).
    pub remaining_percent: u8,
    /// ISO-8601 UTC reset timestamp when provided by `agy`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reset_time: Option<String>,
    /// Human-readable reset/limit description when provided by `agy`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
}

impl QuotaBucket {
    /// Computes `(remaining_permille, used_percent, remaining_percent)` from
    /// a raw `remaining_fraction` in `[0.0, 1.0]`.
    pub fn percentages_from_remaining_fraction(remaining_fraction: f64) -> Option<(u16, u8, u8)> {
        if !remaining_fraction.is_finite() {
            return None;
        }
        let clamped = remaining_fraction.clamp(0.0, 1.0);
        let remaining_permille = (clamped * 1000.0).round().clamp(0.0, 1000.0) as u16;
        let used_percent = if clamped <= 0.0 {
            100
        } else if clamped >= 1.0 {
            0
        } else {
            (((1.0 - clamped) * 100.0).round() as u8).min(99)
        };
        let remaining_percent = 100u8.saturating_sub(used_percent);
        Some((remaining_permille, used_percent, remaining_percent))
    }

    /// Localized display name for the model group (`Gemini 模型`, `Claude 与 GPT 模型`, etc.).
    pub fn localized_group_name(&self) -> Option<String> {
        let raw = self.group_name.as_deref()?.trim();
        if raw.is_empty() {
            return None;
        }
        match raw.to_ascii_lowercase().as_str() {
            "gemini models" => Some("Gemini 模型".to_string()),
            "claude and gpt models" => Some("Claude 与 GPT 模型".to_string()),
            _ => Some(raw.to_string()),
        }
    }

    pub fn window_display_label(&self) -> String {
        match self.period {
            QuotaPeriodKind::FiveHour | QuotaPeriodKind::Weekly => {
                self.period.display_label().to_string()
            }
            QuotaPeriodKind::Unknown => {
                let w = self.window.trim();
                if !w.is_empty() {
                    format!("{w} 窗口")
                } else if !self.id.trim().is_empty() {
                    self.id.clone()
                } else {
                    "配额窗口".to_string()
                }
            }
        }
    }
}

/// Cached account quota snapshot queried from `agy --print=/usage --output-format stream-json`.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct AgyQuotaSnapshot {
    pub buckets: Vec<QuotaBucket>,
    pub fetched_at_ms: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    pub source: String,
}

impl AgyQuotaSnapshot {
    /// Extracts the leading alphabetic model family token (`gemini`, `claude`, `gpt`, etc.).
    fn model_family_prefix(model_id: &str) -> Option<String> {
        let trimmed = model_id.trim();
        let after_slash = trimmed
            .rsplit_once('/')
            .map_or(trimmed, |(_, rest)| rest)
            .trim();
        let family: String = after_slash
            .chars()
            .take_while(|c| c.is_ascii_alphabetic())
            .map(|c| c.to_ascii_lowercase())
            .collect();
        (!family.is_empty()).then_some(family)
    }

    fn group_order_for_model(&self, model_id: &str) -> Option<u16> {
        let family = Self::model_family_prefix(model_id)?;
        self.buckets.iter().find_map(|bucket| {
            let group = bucket.group_name.as_deref()?;
            let matched = group
                .to_ascii_lowercase()
                .split(|c: char| !c.is_ascii_alphanumeric())
                .any(|word| word == family);
            matched.then_some(bucket.group_order)
        })
    }

    fn pick_leading<'a>(buckets: &[&'a QuotaBucket]) -> Option<&'a QuotaBucket> {
        buckets
            .iter()
            .copied()
            .min_by(|left, right| {
                let left_5h = left.period == QuotaPeriodKind::FiveHour;
                let right_5h = right.period == QuotaPeriodKind::FiveHour;
                right_5h
                    .cmp(&left_5h)
                    .then_with(|| right.used_percent.cmp(&left.used_percent))
            })
    }

    /// Selects the primary quota bucket for `model_id`:
    /// matches the model's family group first, prefers the 5-hour window over weekly, then highest usage.
    pub fn leading_bucket_for_model(&self, model_id: Option<&str>) -> Option<&QuotaBucket> {
        if self.buckets.is_empty() {
            return None;
        }
        let matching_group = model_id.and_then(|m| self.group_order_for_model(m));
        if let Some(group_order) = matching_group {
            let filtered: Vec<&QuotaBucket> = self
                .buckets
                .iter()
                .filter(|b| b.group_order == group_order)
                .collect();
            if let Some(best) = Self::pick_leading(&filtered) {
                return Some(best);
            }
        }
        let all: Vec<&QuotaBucket> = self.buckets.iter().collect();
        Self::pick_leading(&all)
    }

    /// Returns all buckets ordered with the leading bucket first, then same-group buckets,
    /// then remaining groups ordered by `group_order` and `period.rank()`.
    pub fn ordered_buckets_for_model(&self, model_id: Option<&str>) -> Vec<&QuotaBucket> {
        let Some(leading) = self.leading_bucket_for_model(model_id) else {
            return Vec::new();
        };
        let mut rest: Vec<&QuotaBucket> = self
            .buckets
            .iter()
            .filter(|b| !std::ptr::eq(*b, leading))
            .collect();
        rest.sort_by(|left, right| {
            let left_same = left.group_order == leading.group_order;
            let right_same = right.group_order == leading.group_order;
            right_same
                .cmp(&left_same)
                .then_with(|| left.group_order.cmp(&right.group_order))
                .then_with(|| left.period.rank().cmp(&right.period.rank()))
        });
        let mut out = Vec::with_capacity(self.buckets.len());
        out.push(leading);
        out.extend(rest);
        out
    }
}

/// Truthful per-session usage, performance, cache, and cost telemetry snapshot.
///
/// Fixed-point integer units (`permille`, `tok/s * 10`, `micro-USD`) keep `Eq` deterministic
/// across `CoreEvent`, SQLite JSON persistence, and UI snapshots. Any unmeasured field is `None`.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct SessionUsageSnapshot {
    // --- Context window ---
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context_used_tokens: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context_window_tokens: Option<u64>,
    /// Context utilization scaled to `0..=1000` (`192` = `19.2%`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context_usage_permille: Option<u16>,

    // --- Cumulative session token totals ---
    /// Total input tokens across recorded requests (`uncached + cached_read + cached_write`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub input_tokens: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub uncached_input_tokens: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cached_read_tokens: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cached_write_tokens: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output_tokens: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reasoning_output_tokens: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub total_tokens: Option<u64>,

    // --- Cache hit rates (`0..=1000` permille) ---
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub latest_cache_hit_permille: Option<u16>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_cache_hit_permille: Option<u16>,

    // --- Performance metrics ---
    /// Host-observed time to first visible output token/thought for the latest turn (ms).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ttft_ms: Option<u64>,
    /// Native per-request TTFT decoded from agy's local conversation DB when available (ms).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub latest_request_ttft_ms: Option<u64>,
    /// Latest turn output generation speed in tenths of tok/s (`642` = `64.2 tok/s`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output_tokens_per_sec_x10: Option<u32>,
    /// Session-wide average output generation speed in tenths of tok/s.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_output_tokens_per_sec_x10: Option<u32>,
    /// Cumulative generated output tokens across timed streaming windows in this session (`WO-152`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_timed_output_tokens: Option<u64>,
    /// Cumulative active LLM streaming output duration (ms) across timed windows in this session (`WO-152`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_timed_output_ms: Option<u64>,
    /// Total duration of the latest turn (ms).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub turn_duration_ms: Option<u64>,

    // --- Token cost estimation (micro-USD: 1_000_000 = $1.00) ---
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub estimated_cost_micros: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub input_cost_micros: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cache_read_cost_micros: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cache_write_cost_micros: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output_cost_micros: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cost_source: Option<CostSource>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pricing_table_source: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub unpriced_models: Vec<String>,

    // --- Metadata & provenance ---
    #[serde(default)]
    pub request_count: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_model_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub data_source: Option<String>,
}

impl SessionUsageSnapshot {
    pub fn empty() -> Self {
        Self::default()
    }

    pub fn is_empty(&self) -> bool {
        self.context_used_tokens.is_none()
            && self.context_window_tokens.is_none()
            && self.input_tokens.is_none()
            && self.output_tokens.is_none()
            && self.total_tokens.is_none()
            && self.cached_read_tokens.is_none()
            && self.cached_write_tokens.is_none()
            && self.latest_cache_hit_permille.is_none()
            && self.session_cache_hit_permille.is_none()
            && self.ttft_ms.is_none()
            && self.latest_request_ttft_ms.is_none()
            && self.output_tokens_per_sec_x10.is_none()
            && self.session_output_tokens_per_sec_x10.is_none()
            && self.turn_duration_ms.is_none()
            && self.estimated_cost_micros.is_none()
    }

    /// Computes permille (`0..=1000`) from `numerator / denominator`, returning `None` if `denominator == 0`.
    pub fn ratio_permille(numerator: u64, denominator: u64) -> Option<u16> {
        if denominator == 0 {
            return None;
        }
        let ratio = (numerator as f64 / denominator as f64).clamp(0.0, 1.0);
        Some((ratio * 1000.0).round().clamp(0.0, 1000.0) as u16)
    }

    /// Computes tenths of tok/s from `(tokens, duration_ms)` using exact overflow-safe `u128`
    /// half-up rounding, returning `None` if `tokens == 0` or `duration_ms == 0`.
    pub fn speed_x10(tokens: u64, duration_ms: u64) -> Option<u32> {
        if tokens == 0 || duration_ms == 0 {
            return None;
        }
        let dur = u128::from(duration_ms);
        let scaled = u128::from(tokens)
            .checked_mul(10_000)
            .and_then(|v| v.checked_add(dur / 2))
            .map(|v| v / dur)
            .unwrap_or(u128::from(u32::MAX));
        Some(scaled.clamp(1, u128::from(u32::MAX)) as u32)
    }

    /// Records one freshly measured generation window `(output_tokens, stream_duration_ms)`,
    /// updating BOTH latest-request TPS (`output_tokens_per_sec_x10`) and persisted cumulative
    /// session average TPS (`session_output_tokens_per_sec_x10`) (`WO-152`).
    pub fn record_output_speed_sample(
        &mut self,
        output_tokens: u64,
        stream_duration_ms: u64,
    ) -> Option<u32> {
        let speed = Self::speed_x10(output_tokens, stream_duration_ms)?;
        self.output_tokens_per_sec_x10 = Some(speed);
        let next_tokens = self
            .session_timed_output_tokens
            .unwrap_or(0)
            .saturating_add(output_tokens);
        let next_ms = self
            .session_timed_output_ms
            .unwrap_or(0)
            .saturating_add(stream_duration_ms);
        self.session_timed_output_tokens = Some(next_tokens);
        self.session_timed_output_ms = Some(next_ms);
        self.session_output_tokens_per_sec_x10 = Self::speed_x10(next_tokens, next_ms);
        Some(speed)
    }

    /// Replaces cumulative session timed output totals from an authoritative multi-step scan
    /// (e.g. native agy conversation DB), preserving existing session TPS when inputs are zero.
    pub fn set_session_speed_totals(
        &mut self,
        timed_output_tokens: u64,
        timed_output_ms: u64,
    ) -> Option<u32> {
        let speed = Self::speed_x10(timed_output_tokens, timed_output_ms)?;
        self.session_timed_output_tokens = Some(timed_output_tokens);
        self.session_timed_output_ms = Some(timed_output_ms);
        self.session_output_tokens_per_sec_x10 = Some(speed);
        Some(speed)
    }

    /// Refreshes `context_usage_permille` from `context_used_tokens` & `context_window_tokens`.
    pub fn recompute_context_permille(&mut self) {
        self.context_usage_permille = match (self.context_used_tokens, self.context_window_tokens) {
            (Some(used), Some(win)) if win > 0 => Self::ratio_permille(used, win),
            _ => None,
        };
    }

    /// Effective TTFT (ms): prefers native per-request TTFT when present, else host-observed turn TTFT.
    pub fn effective_ttft_ms(&self) -> Option<u64> {
        self.latest_request_ttft_ms.or(self.ttft_ms)
    }

    /// Effective output speed (`tok/s * 10`): prefers latest turn speed, else session average.
    pub fn effective_speed_x10(&self) -> Option<u32> {
        self.output_tokens_per_sec_x10
            .or(self.session_output_tokens_per_sec_x10)
    }

    /// Effective cache hit rate (`0..=1000`): prefers latest request hit rate, else session hit rate.
    pub fn effective_cache_hit_permille(&self) -> Option<u16> {
        self.latest_cache_hit_permille
            .or(self.session_cache_hit_permille)
    }
}

/// Formats a `0..=1000` permille value cleanly (`94.9%`, `100%`, `0%`).
pub fn format_permille_percent(permille: u16) -> String {
    let clamped = permille.min(1000);
    if clamped % 10 == 0 {
        format!("{}%", clamped / 10)
    } else {
        format!("{}.{}%", clamped / 10, clamped % 10)
    }
}

/// Formats latency in milliseconds (`420ms`, `1.4s`, `1m 12s`) using widened `u128` rounding
/// so extreme `u64::MAX` inputs never overflow.
pub fn format_duration_ms(ms: u64) -> String {
    if ms < 1_000 {
        format!("{ms}ms")
    } else if ms < 60_000 {
        let tenths = (u128::from(ms) + 50) / 100;
        if tenths % 10 == 0 {
            format!("{}s", tenths / 10)
        } else {
            format!("{}.{}s", tenths / 10, tenths % 10)
        }
    } else {
        let total_secs = (u128::from(ms) + 500) / 1_000;
        let mins = total_secs / 60;
        let rem = total_secs % 60;
        format!("{mins}m {rem:02}s")
    }
}

/// Formats speed from tenths of tok/s (`64.2 tok/s`, `128 tok/s`) using widened `u64` rounding
/// so `u32::MAX` inputs never overflow.
pub fn format_speed_x10(speed_x10: u32) -> String {
    if speed_x10 >= 1000 {
        let rounded = (u64::from(speed_x10) + 5) / 10;
        format!("{rounded} tok/s")
    } else if speed_x10 % 10 == 0 {
        format!("{} tok/s", speed_x10 / 10)
    } else {
        format!("{}.{} tok/s", speed_x10 / 10, speed_x10 % 10)
    }
}

/// Formats micro-USD (`1_000_000` = `$1.00`) in compact `$0.042` / `$1.25` style,
/// optionally prefixing `≥` when unpriced models exist.
pub fn format_cost_micros(micros: u64, has_unpriced_models: bool) -> String {
    let usd = micros as f64 / 1_000_000.0;
    let body = if usd >= 1.0 {
        format!("${usd:.2}")
    } else if usd >= 0.001 || micros == 0 {
        format!("${usd:.3}")
    } else {
        format!("${usd:.4}")
    };
    if has_unpriced_models {
        format!("≥{body}")
    } else {
        body
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quota_bucket_remaining_fraction_matches_expected_rounding() {
        assert_eq!(
            QuotaBucket::percentages_from_remaining_fraction(1.0),
            Some((1000, 0, 100))
        );
        assert_eq!(
            QuotaBucket::percentages_from_remaining_fraction(0.0),
            Some((0, 100, 0))
        );
        assert_eq!(
            QuotaBucket::percentages_from_remaining_fraction(0.99569994),
            Some((996, 0, 100))
        );
        assert_eq!(
            QuotaBucket::percentages_from_remaining_fraction(0.94900149),
            Some((949, 5, 95))
        );
        assert_eq!(
            QuotaBucket::percentages_from_remaining_fraction(0.001),
            Some((1, 99, 1))
        );
        assert_eq!(
            QuotaBucket::percentages_from_remaining_fraction(f64::NAN),
            None
        );
    }

    #[test]
    fn quota_projection_picks_matching_model_group_and_prefers_5h_window() {
        let snap = AgyQuotaSnapshot {
            fetched_at_ms: 1_700_000_000_000,
            description: None,
            source: "agy --print=/usage".into(),
            buckets: vec![
                QuotaBucket {
                    id: "gemini-weekly".into(),
                    group_name: Some("Gemini Models".into()),
                    group_order: 0,
                    window: "weekly".into(),
                    period: QuotaPeriodKind::Weekly,
                    remaining_permille: 949,
                    used_percent: 5,
                    remaining_percent: 95,
                    reset_time: Some("2026-12-26T02:44:20Z".into()),
                    description: None,
                },
                QuotaBucket {
                    id: "gemini-5h".into(),
                    group_name: Some("Gemini Models".into()),
                    group_order: 0,
                    window: "5h".into(),
                    period: QuotaPeriodKind::FiveHour,
                    remaining_permille: 996,
                    used_percent: 0,
                    remaining_percent: 100,
                    reset_time: Some("2026-12-20T04:41:26Z".into()),
                    description: None,
                },
                QuotaBucket {
                    id: "3p-weekly".into(),
                    group_name: Some("Claude and GPT models".into()),
                    group_order: 1,
                    window: "weekly".into(),
                    period: QuotaPeriodKind::Weekly,
                    remaining_permille: 881,
                    used_percent: 12,
                    remaining_percent: 88,
                    reset_time: Some("2026-12-26T13:19:26Z".into()),
                    description: None,
                },
                QuotaBucket {
                    id: "3p-5h".into(),
                    group_name: Some("Claude and GPT models".into()),
                    group_order: 1,
                    window: "5h".into(),
                    period: QuotaPeriodKind::FiveHour,
                    remaining_permille: 1000,
                    used_percent: 0,
                    remaining_percent: 100,
                    reset_time: None,
                    description: None,
                },
            ],
        };

        let gemini = snap
            .leading_bucket_for_model(Some("gemini-4-neon-high"))
            .expect("gemini bucket");
        assert_eq!(gemini.id, "gemini-5h");

        let claude = snap
            .leading_bucket_for_model(Some("claude-opus-5-5"))
            .expect("claude bucket");
        assert_eq!(claude.id, "3p-5h");

        let ordered = snap.ordered_buckets_for_model(Some("claude-opus-5-5"));
        let ids: Vec<&str> = ordered.iter().map(|b| b.id.as_str()).collect();
        assert_eq!(ids, vec!["3p-5h", "3p-weekly", "gemini-5h", "gemini-weekly"]);
    }

    #[test]
    fn formatting_helpers_match_expected_precision() {
        assert_eq!(format_permille_percent(949), "94.9%");
        assert_eq!(format_permille_percent(1000), "100%");
        assert_eq!(format_duration_ms(450), "450ms");
        assert_eq!(format_duration_ms(1_420), "1.4s");
        assert_eq!(format_duration_ms(75_000), "1m 15s");
        assert_eq!(format_speed_x10(642), "64.2 tok/s");
        assert_eq!(format_speed_x10(1284), "128 tok/s");
        assert_eq!(format_cost_micros(42_000, false), "$0.042");
        assert_eq!(format_cost_micros(42_000, true), "≥$0.042");
        assert_eq!(format_cost_micros(1_250_000, false), "$1.25");
        assert_eq!(format_cost_micros(400, false), "$0.0004");
        // Overflow boundary checks (P1-4)
        assert!(format_duration_ms(u64::MAX).ends_with('s'));
        assert!(format_speed_x10(u32::MAX).ends_with(" tok/s"));
    }

    #[test]
    fn wo152_speed_x10_handles_zero_rounding_and_extreme_values() {
        assert_eq!(SessionUsageSnapshot::speed_x10(0, 1_000), None);
        assert_eq!(SessionUsageSnapshot::speed_x10(100, 0), None);
        assert_eq!(SessionUsageSnapshot::speed_x10(0, 0), None);
        // 1500 tokens in 10_000 ms => 150.0 tok/s => 1500
        assert_eq!(SessionUsageSnapshot::speed_x10(1_500, 10_000), Some(1_500));
        // 642 tokens in 10_000 ms => 64.2 tok/s => 642
        assert_eq!(SessionUsageSnapshot::speed_x10(642, 10_000), Some(642));
        // 1 token in 100_000 ms => 0.01 tok/s => clamps cleanly to minimum 1 (0.1 tok/s)
        assert_eq!(SessionUsageSnapshot::speed_x10(1, 100_000), Some(1));
        // Overflow-safe clamp to u32::MAX without panic
        assert_eq!(SessionUsageSnapshot::speed_x10(u64::MAX, 1), Some(u32::MAX));
    }

    #[test]
    fn wo152_stream_generation_meter_excludes_ttft_tools_approvals_and_isolates_requests() {
        let mut meter = StreamGenerationMeter::new();

        // Request #1: 0..1000ms TTFT prefill (ignored), 1000..3000ms reasoning + text streaming,
        // then 3000..33000ms tool execution (30s) + 33000..93000ms approval wait (60s) (all paused!).
        meter.on_reasoning_delta_ms(1_000);
        meter.on_text_delta_ms(2_200);
        meter.pause_ms(3_000); // tool starts at 3s
        meter.pause_ms(33_000); // idempotent pause on approval wait

        let w1 = meter.take_window_ms(93_000);
        assert_eq!(w1.duration_ms, 2_000);
        assert!(w1.has_reasoning_deltas);
        assert!(w1.has_text_deltas);
        // Reasoning deltas were streamed inside [1000, 3000] -> total output tokens (200) match denominator (2s) => 100.0 tok/s.
        assert_eq!(w1.effective_output_tokens(200, Some(120)), 200);
        assert_eq!(
            SessionUsageSnapshot::speed_x10(w1.effective_output_tokens(200, Some(120)), w1.duration_ms),
            Some(1_000)
        );

        // Request #2 after tool completes: 93000..95000ms prefill wait (excluded),
        // 95000..97000ms visible text ONLY (hidden reasoning had NO deltas!).
        meter.on_text_delta_ms(95_000);
        let w2 = meter.take_window_ms(97_000);
        assert_eq!(w2.duration_ms, 2_000);
        assert!(!w2.has_reasoning_deltas);
        assert!(w2.has_text_deltas);
        // Hidden reasoning (1800 tok) occurred before 95000ms -> subtract it so only 200 streamed visible tokens / 2s = 100.0 tok/s!
        assert_eq!(w2.effective_output_tokens(2_000, Some(1_800)), 200);
        assert_eq!(
            SessionUsageSnapshot::speed_x10(
                w2.effective_output_tokens(2_000, Some(1_800)),
                w2.duration_ms
            ),
            Some(1_000)
        );

        // Duplicate empty window after take_window returns 0 duration -> no fake TPS.
        let w_dup = meter.take_window_ms(99_000);
        assert_eq!(w_dup.duration_ms, 0);
        assert_eq!(w_dup.effective_output_tokens(200, None), 0);
    }

    #[test]
    fn wo152_session_usage_separates_latest_and_cumulative_tps_across_serde_roundtrip() {
        let mut snap = SessionUsageSnapshot::default();
        // Turn 1: 500 tokens in 5s => 100.0 tok/s
        assert_eq!(snap.record_output_speed_sample(500, 5_000), Some(1_000));
        assert_eq!(snap.output_tokens_per_sec_x10, Some(1_000));
        assert_eq!(snap.session_output_tokens_per_sec_x10, Some(1_000));

        // Simulate SQLite JSON persistence + cold reload
        let json = serde_json::to_string(&snap).unwrap();
        let mut restored: SessionUsageSnapshot = serde_json::from_str(&json).unwrap();
        assert_eq!(restored.output_tokens_per_sec_x10, Some(1_000));
        assert_eq!(restored.session_timed_output_tokens, Some(500));
        assert_eq!(restored.session_timed_output_ms, Some(5_000));

        // Turn 2 after cold reload: 300 tokens in 5s => latest 60.0 tok/s, session avg 800 / 10s = 80.0 tok/s!
        assert_eq!(restored.record_output_speed_sample(300, 5_000), Some(600));
        assert_eq!(restored.output_tokens_per_sec_x10, Some(600));
        assert_eq!(restored.session_output_tokens_per_sec_x10, Some(800));
        assert_eq!(restored.session_timed_output_tokens, Some(800));
        assert_eq!(restored.session_timed_output_ms, Some(10_000));
    }

    #[test]
    fn wo152_r1_quota_window_sample_merge_resets_on_rollover_and_preserves_same_window() {
        let r1 = 1_798_200_000_000_i64;
        let r2 = r1 + 5 * 3_600_000;
        let old = QuotaWindowUsageSample {
            cost_micros: 8_000_000,
            tokens: 1_000_000,
            reset_at_ms: Some(r1),
        };

        // Same window + empty 0/0 incoming preserves previous non-empty sample.
        assert_eq!(
            QuotaWindowUsageSample::merge_local_query(
                Some(old),
                QuotaWindowUsageSample {
                    cost_micros: 0,
                    tokens: 0,
                    reset_at_ms: Some(r1),
                }
            ),
            Some(old)
        );

        // Same window + higher incoming upgrades monotonically.
        let higher = QuotaWindowUsageSample {
            cost_micros: 9_500_000,
            tokens: 1_200_000,
            reset_at_ms: Some(r1),
        };
        assert_eq!(
            QuotaWindowUsageSample::merge_local_query(Some(old), higher),
            Some(higher)
        );

        // Rolled-over window with smaller new-window spend MUST NOT stick to old $8.00 max!
        let new_small = QuotaWindowUsageSample {
            cost_micros: 250_000,
            tokens: 40_000,
            reset_at_ms: Some(r2),
        };
        assert_eq!(
            QuotaWindowUsageSample::merge_local_query(Some(old), new_small),
            Some(new_small)
        );

        // Rolled-over window with empty $0.00 spend MUST return None to evict stale key!
        assert_eq!(
            QuotaWindowUsageSample::merge_local_query(
                Some(old),
                QuotaWindowUsageSample {
                    cost_micros: 0,
                    tokens: 0,
                    reset_at_ms: Some(r2),
                }
            ),
            None
        );

        // Undated stale cached value MUST NOT leak into a freshly dated window!
        let undated = QuotaWindowUsageSample {
            cost_micros: 7_000_000,
            tokens: 900_000,
            reset_at_ms: None,
        };
        assert_eq!(
            QuotaWindowUsageSample::merge_local_query(Some(undated), new_small),
            Some(new_small)
        );
    }
}
