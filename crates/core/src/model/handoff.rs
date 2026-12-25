//! Pure, GPUI-free domain types, state machines, six-gate rate-limit evaluator,
//! workspace drift detector, and deterministic 12/16 KiB carried-context packer for
//! cross-engine in-place handoff (`WO-154`).

use std::collections::BTreeSet;

use serde::{Deserialize, Serialize};

use super::cards::PayloadBlobMeta;
use super::composer::ThinkingLevel;
use super::next_prompts::{clean_diagnostic, strip_prediction_instruction};
use super::{HarnessKind, SequencedTranscriptItem};
use crate::store::truncate_utf8_bytes;

/// Tier 1 budget: full verbatim incremental turns up to 12 KiB.
pub const HANDOFF_TIER1_MAX_BYTES: usize = 12 * 1024;
/// Tier 2 hard ceiling: three-band folded summary up to 16 KiB.
pub const HANDOFF_TIER2_MAX_BYTES: usize = 16 * 1024;
/// Maximum single user message slice inside Tier 1 / Tier 2 packing (4 KiB).
pub const HANDOFF_SINGLE_USER_MAX_BYTES: usize = 4 * 1024;
/// Maximum single assistant reply slice inside Tier 1 / latest turn (6 KiB).
pub const HANDOFF_SINGLE_ASSISTANT_MAX_BYTES: usize = 6 * 1024;
/// Maximum compact tool summary snippet per tool call (256 B).
pub const HANDOFF_TOOL_SUMMARY_MAX_BYTES: usize = 256;
/// Tier 2 Section 1 (anchor + workspace facts + changed files) budget (3 KiB).
pub const HANDOFF_TIER2_ANCHOR_MAX_BYTES: usize = 3 * 1024;
/// Tier 2 Section 2 (folded middle turns + CLI lookup hints) budget (2 KiB).
pub const HANDOFF_TIER2_MIDDLE_MAX_BYTES: usize = 2 * 1024;
/// Tier 2 Section 3 (recent verbatim turns tail) budget (11 KiB).
pub const HANDOFF_TIER2_TAIL_MAX_BYTES: usize = 11 * 1024;

pub const CROSS_HARNESS_HANDOVER_OPEN_TAG: &str = "<cross_harness_handover>\n";
pub const CROSS_HARNESS_HANDOVER_CLOSE_TAG: &str = "\n</cross_harness_handover>";
pub const WORKSPACE_DRIFT_WARNING_OPEN_TAG: &str = "<workspace_drift_warning>\n";
pub const WORKSPACE_DRIFT_WARNING_CLOSE_TAG: &str = "\n</workspace_drift_warning>";

/// What initiated a cross-engine handoff edge in `thread_handoffs`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HandoffTriggerKind {
    ManualSwitch,
    RateLimitRetry,
    RateLimitContinue,
    QuotaRecoveredReturn,
}

impl HandoffTriggerKind {
    pub const fn code(self) -> &'static str {
        match self {
            Self::ManualSwitch => "manual_switch",
            Self::RateLimitRetry => "rate_limit_retry",
            Self::RateLimitContinue => "rate_limit_continue",
            Self::QuotaRecoveredReturn => "quota_recovered_return",
        }
    }

    pub fn from_code(raw: &str) -> Self {
        match raw.trim().to_ascii_lowercase().as_str() {
            "rate_limit_retry" => Self::RateLimitRetry,
            "rate_limit_continue" => Self::RateLimitContinue,
            "quota_recovered_return" => Self::QuotaRecoveredReturn,
            _ => Self::ManualSwitch,
        }
    }

    pub const fn badge_label(self) -> &'static str {
        match self {
            Self::ManualSwitch => "手动切换",
            Self::RateLimitRetry => "限流一键重试",
            Self::RateLimitContinue => "限流半途续跑",
            Self::QuotaRecoveredReturn => "额度恢复切回",
        }
    }
}

/// Whether a handoff creates a fresh physical thread or re-activates an earlier physical thread
/// in the same chain (`1:1` physical thread <-> native session invariant).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HandoffMode {
    #[default]
    FreshThread,
    ResumeExisting,
}

impl HandoffMode {
    pub const fn code(self) -> &'static str {
        match self {
            Self::FreshThread => "fresh_thread",
            Self::ResumeExisting => "resume_existing",
        }
    }

    pub fn from_code(raw: &str) -> Self {
        match raw.trim().to_ascii_lowercase().as_str() {
            "resume_existing" => Self::ResumeExisting,
            _ => Self::FreshThread,
        }
    }
}

/// Capacity tier selected by the deterministic carried-context packer.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HandoverContextTier {
    Tier1Verbatim,
    Tier2FoldedSummary,
}

impl HandoverContextTier {
    pub const fn label(self) -> &'static str {
        match self {
            Self::Tier1Verbatim => "完整增量直传",
            Self::Tier2FoldedSummary => "智能折叠摘要",
        }
    }
}

/// Persisted directed handoff edge from `thread_handoffs` enriched with endpoint harness/model info.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ThreadHandoffEdge {
    pub id: String,
    pub chain_id: String,
    pub ordinal: i64,
    pub from_thread_id: String,
    pub from_harness: HarnessKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub from_model_id: Option<String>,
    pub from_item_seq: i64,
    pub to_thread_id: String,
    pub to_harness: HarnessKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub to_model_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub to_thinking_level: Option<ThinkingLevel>,
    pub to_start_item_seq: i64,
    pub trigger_kind: HandoffTriggerKind,
    pub handoff_mode: HandoffMode,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_user_item_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub from_cwd: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub from_git_branch: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub from_git_head_sha: Option<String>,
    pub carried_bytes: usize,
    pub omitted_turns: usize,
    pub created_at_ms: i64,
    /// Optional human-readable audit summary of workspace drift or fallback at commit time.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub drift_summary: Option<String>,
    /// Cleaned read-only summary preview shown inside the expandable divider drawer.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub carried_preview: Option<String>,
}

/// Summary of one physical thread participating in a handoff chain.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HandoffSegmentSummary {
    pub thread_id: String,
    pub harness: HarnessKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thinking_level: Option<ThinkingLevel>,
    pub has_native_session: bool,
    pub is_head: bool,
    pub turn_count: usize,
    pub updated_at_ms: i64,
}

/// One chronological episode slice within a handoff chain (derived strictly from `thread_handoffs`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HandoffEpisodeSlice {
    pub episode_index: usize,
    pub thread_id: String,
    pub harness: HarnessKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thinking_level: Option<ThinkingLevel>,
    pub seq_start: i64,
    /// Inclusive upper `item_seq` bound for closed historical episodes; `None` for the live tail.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub seq_end_inclusive: Option<i64>,
    /// Directed handoff edge that entered this episode (`None` for Episode 0).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub incoming_edge: Option<ThreadHandoffEdge>,
}

/// Complete handoff chain metadata synchronized between SQLite, Core events, and WorkbenchStore.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HandoffChainSnapshot {
    pub chain_id: String,
    pub head_thread_id: String,
    pub title: String,
    pub segments: Vec<HandoffSegmentSummary>,
    pub edges: Vec<ThreadHandoffEdge>,
    pub episodes: Vec<HandoffEpisodeSlice>,
}

impl HandoffChainSnapshot {
    /// Returns all unique harnesses that participated in this chain up to now.
    pub fn participating_harnesses(&self) -> Vec<HarnessKind> {
        let mut seen = BTreeSet::new();
        let mut out = Vec::new();
        for seg in &self.segments {
            if seen.insert(seg.harness) {
                out.push(seg.harness);
            }
        }
        out
    }

    /// Finds the most recent earlier physical thread in this chain for `harness` (excluding the
    /// currently active head thread) that retains a usable native session ID.
    pub fn earlier_segment_for(&self, harness: HarnessKind) -> Option<&HandoffSegmentSummary> {
        self.segments
            .iter()
            .rev()
            .find(|seg| seg.harness == harness && seg.thread_id != self.head_thread_id)
    }

    /// Counts user turns across episodes strictly after `thread_id` was last left.
    pub fn missed_turns_since_thread(&self, earlier_thread_id: &str) -> usize {
        let last_idx = self
            .episodes
            .iter()
            .rposition(|ep| ep.thread_id == earlier_thread_id);
        let Some(idx) = last_idx else {
            return 0;
        };
        let mut missed = 0usize;
        for ep in self.episodes.iter().skip(idx + 1) {
            if let Some(seg) = self.segments.iter().find(|s| s.thread_id == ep.thread_id) {
                missed = missed.saturating_add(seg.turn_count.max(1));
            }
        }
        missed
    }

    /// Compact route label for sidebar / tab badges (e.g. `Codex→Pi` or `⇄ 3`).
    pub fn compact_route_label(&self) -> Option<String> {
        if self.episodes.len() < 2 {
            return None;
        }
        if self.episodes.len() == 2 {
            let a = short_harness_badge(self.episodes[0].harness);
            let b = short_harness_badge(self.episodes[1].harness);
            return Some(format!("{a}→{b}"));
        }
        Some(format!("⇄ {}", self.episodes.len()))
    }

    /// Human-readable hover tooltip describing all episodes in the chain without exposing internal
    /// thread IDs.
    pub fn route_tooltip(&self) -> String {
        self.episodes
            .iter()
            .enumerate()
            .map(|(i, ep)| {
                let name = display_harness_name(ep.harness);
                let tail = if i + 1 == self.episodes.len() {
                    " · 当前活跃"
                } else {
                    ""
                };
                format!("第 {} 段：{name}{tail}", i + 1)
            })
            .collect::<Vec<_>>()
            .join("\n")
    }
}

pub const fn short_harness_badge(harness: HarnessKind) -> &'static str {
    match harness {
        HarnessKind::Codex => "Codex",
        HarnessKind::Pi => "Pi",
        HarnessKind::Agy => "Agy",
    }
}

pub const fn display_harness_name(harness: HarnessKind) -> &'static str {
    match harness {
        HarnessKind::Codex => "Codex",
        HarnessKind::Pi => "Pi",
        HarnessKind::Agy => "Antigravity",
    }
}

/// Deterministic chronological partition of a handoff chain into episodes from its `edges`.
///
/// Works identically for fresh hops (`T1 -> T2 -> T3`) and return hops (`T1 -> T2 -> T1`),
/// ensuring each episode spans the exact `item_seq` window owned by that segment.
pub fn compute_chain_episodes(
    chain_root_id: &str,
    segments: &[HandoffSegmentSummary],
    edges: &[ThreadHandoffEdge],
) -> Vec<HandoffEpisodeSlice> {
    let seg_meta = |tid: &str| {
        segments
            .iter()
            .find(|s| s.thread_id == tid)
            .map(|s| (s.harness, s.model_id.clone(), s.thinking_level))
    };

    if edges.is_empty() {
        let (harness, model_id, thinking_level) = seg_meta(chain_root_id)
            .unwrap_or((HarnessKind::Codex, None, None));
        return vec![HandoffEpisodeSlice {
            episode_index: 0,
            thread_id: chain_root_id.to_string(),
            harness,
            model_id,
            thinking_level,
            seq_start: 1,
            seq_end_inclusive: None,
            incoming_edge: None,
        }];
    }

    let mut episodes = Vec::with_capacity(edges.len() + 1);
    let first = &edges[0];
    let (h0, m0, th0) = seg_meta(&first.from_thread_id).unwrap_or((
        first.from_harness,
        first.from_model_id.clone(),
        None,
    ));
    episodes.push(HandoffEpisodeSlice {
        episode_index: 0,
        thread_id: first.from_thread_id.clone(),
        harness: h0,
        model_id: m0,
        thinking_level: th0,
        seq_start: 1,
        seq_end_inclusive: Some(first.from_item_seq.max(0)),
        incoming_edge: None,
    });

    for (idx, edge) in edges.iter().enumerate() {
        let next_end = edges.get(idx + 1).map(|next| next.from_item_seq.max(0));
        let (h, seg_m, seg_th) = seg_meta(&edge.to_thread_id).unwrap_or((
            edge.to_harness,
            edge.to_model_id.clone(),
            edge.to_thinking_level,
        ));
        episodes.push(HandoffEpisodeSlice {
            episode_index: idx + 1,
            thread_id: edge.to_thread_id.clone(),
            harness: h,
            model_id: edge.to_model_id.clone().or(seg_m),
            thinking_level: edge.to_thinking_level.or(seg_th),
            seq_start: edge.to_start_item_seq.max(1),
            seq_end_inclusive: next_end,
            incoming_edge: Some(edge.clone()),
        });
    }

    episodes
}

/// Physical origin metadata for one stitched transcript item displayed in a handoff chain view.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StitchedItemOrigin {
    pub display_item_id: String,
    pub physical_thread_id: String,
    pub original_item_id: String,
    pub original_item_seq: i64,
    pub episode_index: usize,
    pub harness: HarnessKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thinking_level: Option<ThinkingLevel>,
}

/// Loaded items and blob metadata for one historical episode slice prior to the live head tail.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StitchedEpisodeData {
    pub episode: HandoffEpisodeSlice,
    pub items: Vec<SequencedTranscriptItem>,
    #[serde(default)]
    pub payload_blobs: Vec<PayloadBlobMeta>,
}

/// Returns a collision-free in-memory display `item_id` for a historical (non-tail) episode item.
pub fn stitched_prior_item_id(
    episode_index: usize,
    physical_thread_id: &str,
    original_item_id: &str,
) -> String {
    format!("hoff-ep{episode_index}::{physical_thread_id}::{original_item_id}")
}

/// Structured terminal failure classification emitted exclusively from each harness's native
/// protocol error channel (never from generic stdout/tool-log substring scans).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HarnessFailureKind {
    QuotaExhausted,
    RateLimited,
    NetworkTransient,
    AuthError,
    ContextWindowExceeded,
    ContentPolicy,
    Other,
}

impl HarnessFailureKind {
    pub const fn is_rate_or_quota(self) -> bool {
        matches!(self, Self::QuotaExhausted | Self::RateLimited)
    }

    pub const fn to_rate_limit_kind(self) -> Option<RateLimitKind> {
        match self {
            Self::QuotaExhausted => Some(RateLimitKind::QuotaExhausted),
            Self::RateLimited => Some(RateLimitKind::RateLimited),
            _ => None,
        }
    }
}

fn contains_any_ascii_ci(haystack_lower: &str, needles: &[&str]) -> bool {
    needles.iter().any(|n| haystack_lower.contains(n))
}

fn is_non_quota_rejection(lower: &str) -> bool {
    contains_any_ascii_ci(
        lower,
        &[
            "content_policy",
            "content policy",
            "safety",
            "moderation",
            "policy_violation",
            "policy violation",
            "context_length_exceeded",
            "context length exceeded",
            "context_window",
            "context window",
            "maximum context length",
            "too many tokens",
            "invalid_api_key",
            "unauthorized",
            "authentication",
            "permission_denied",
            "forbidden",
            "401",
            "403",
            "502",
            "503",
            "504",
            "bad gateway",
            "gateway timeout",
            "connection reset",
            "connection refused",
        ],
    )
}

/// Classifies a Codex protocol `error` event from `codexErrorInfo` + diagnostic message.
pub fn classify_codex_failure(
    codex_error_info: Option<&str>,
    message: &str,
) -> HarnessFailureKind {
    if let Some(kind) = codex_error_info {
        let k = kind.trim().to_ascii_lowercase();
        if k == "usagelimitexceeded" || k == "usage_limit_exceeded" || k == "quotaexceeded" {
            return HarnessFailureKind::QuotaExhausted;
        }
        if k == "ratelimitexceeded" || k == "rate_limit_exceeded" || k == "toomanyrequests" {
            return HarnessFailureKind::RateLimited;
        }
        if k.contains("contextwindow") || k.contains("context_window") {
            return HarnessFailureKind::ContextWindowExceeded;
        }
        if k.contains("unauthorized") || k.contains("auth") {
            return HarnessFailureKind::AuthError;
        }
        if k.contains("safety") || k.contains("policy") {
            return HarnessFailureKind::ContentPolicy;
        }
    }
    let lower = message.to_ascii_lowercase();
    if is_non_quota_rejection(&lower) {
        if contains_any_ascii_ci(&lower, &["content_policy", "content policy", "safety", "moderation", "policy"]) {
            return HarnessFailureKind::ContentPolicy;
        }
        if contains_any_ascii_ci(&lower, &["context_length", "context length", "context_window", "context window", "too many tokens"]) {
            return HarnessFailureKind::ContextWindowExceeded;
        }
        if contains_any_ascii_ci(&lower, &["401", "403", "unauthorized", "authentication", "permission_denied", "forbidden"]) {
            return HarnessFailureKind::AuthError;
        }
        return HarnessFailureKind::NetworkTransient;
    }
    if contains_any_ascii_ci(
        &lower,
        &[
            "usage limit",
            "usagelimitexceeded",
            "quota reached",
            "quota exceeded",
            "insufficient_quota",
            "billing hard limit",
            "credit balance",
        ],
    ) {
        return HarnessFailureKind::QuotaExhausted;
    }
    if contains_any_ascii_ci(
        &lower,
        &[
            "rate_limit",
            "rate limit",
            "too many requests",
            "http 429",
            "status 429",
            "code 429",
            "429 too many",
        ],
    ) {
        return HarnessFailureKind::RateLimited;
    }
    HarnessFailureKind::Other
}

/// Classifies a settled Pi `AgentEnd` failure (must only be called after `PiIdleCheckOutcome::Idle`
/// when native `auto_retry` has completely finished).
pub fn classify_pi_failure(
    stop_reason: Option<&str>,
    error_message: Option<&str>,
) -> HarnessFailureKind {
    let is_err_stop = matches!(stop_reason, Some("error")) || error_message.is_some();
    if !is_err_stop {
        return HarnessFailureKind::Other;
    }
    let msg = error_message.unwrap_or_default();
    let lower = msg.to_ascii_lowercase();
    if is_non_quota_rejection(&lower) {
        if contains_any_ascii_ci(&lower, &["content_policy", "content policy", "safety", "moderation", "policy"]) {
            return HarnessFailureKind::ContentPolicy;
        }
        if contains_any_ascii_ci(&lower, &["context_length", "context length", "context_window", "context window", "too many tokens"]) {
            return HarnessFailureKind::ContextWindowExceeded;
        }
        if contains_any_ascii_ci(&lower, &["401", "403", "unauthorized", "authentication", "permission_denied", "forbidden", "invalid_api_key"]) {
            return HarnessFailureKind::AuthError;
        }
        return HarnessFailureKind::NetworkTransient;
    }
    if contains_any_ascii_ci(
        &lower,
        &[
            "resource_exhausted",
            "quota exceeded",
            "quota reached",
            "insufficient_quota",
            "usage limit",
            "credit balance",
            "spending limit",
        ],
    ) {
        return HarnessFailureKind::QuotaExhausted;
    }
    if contains_any_ascii_ci(
        &lower,
        &[
            "rate_limit",
            "rate limit",
            "too many requests",
            "overloaded_error",
            "http 429",
            "status 429",
            "code 429",
            "error 429",
            "429 ",
        ],
    ) {
        return HarnessFailureKind::RateLimited;
    }
    HarnessFailureKind::Other
}

/// Classifies an `agy` ACP `session/prompt` terminal JSON-RPC error (strictly separate from
/// background `agy --print=/usage` polling errors).
pub fn classify_agy_failure(code: Option<i64>, message: &str) -> HarnessFailureKind {
    let lower = message.to_ascii_lowercase();
    if is_non_quota_rejection(&lower) {
        if contains_any_ascii_ci(&lower, &["content_policy", "content policy", "safety", "moderation", "policy"]) {
            return HarnessFailureKind::ContentPolicy;
        }
        if contains_any_ascii_ci(&lower, &["context_length", "context length", "context_window", "context window", "too many tokens"]) {
            return HarnessFailureKind::ContextWindowExceeded;
        }
        if contains_any_ascii_ci(&lower, &["401", "403", "unauthorized", "authentication", "permission_denied", "forbidden"]) {
            return HarnessFailureKind::AuthError;
        }
        return HarnessFailureKind::NetworkTransient;
    }
    let has_resource_exhausted = lower.contains("resource_exhausted")
        || lower.contains("quota reached")
        || lower.contains("quota exceeded")
        || lower.contains("usage limit");
    if has_resource_exhausted {
        return HarnessFailureKind::QuotaExhausted;
    }
    let has_rate_429 = lower.contains("rate_limit")
        || lower.contains("rate limit")
        || lower.contains("too many requests")
        || lower.contains("code 429")
        || lower.contains("http 429")
        || lower.contains("status 429")
        || (code == Some(-32603) && lower.contains("429"));
    if has_rate_429 {
        return HarnessFailureKind::RateLimited;
    }
    HarnessFailureKind::Other
}

/// Category shown on the stream-bottom `RateLimitNoticeCard`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RateLimitKind {
    QuotaExhausted,
    RateLimited,
}

impl RateLimitKind {
    pub const fn badge_label(self) -> &'static str {
        match self {
            Self::QuotaExhausted => "额度已耗尽",
            Self::RateLimited => "触发速率限制",
        }
    }
}

/// Action policy derived from real persisted turn evidence on a rate-limited turn.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RateLimitActionMode {
    /// Zero side-effects: safe to one-click replay the original user turn on a backup engine.
    ReplayCleanTurn { source_user_item_id: String },
    /// Partial text/thinking/tool activity or uncertain proof: never auto-rollback; continue on backup.
    ContinueFromPartial,
    /// Contradictory terminal state (e.g. Codex `error(usageLimitExceeded)` followed by
    /// `turn/completed(status=completed)`): hide one-click replay and ask user to verify output.
    VerifyOnly,
}

/// Pure input struct for the six-gate rate-limit card rule.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RateLimitGateInput {
    /// Gate 1: Failure belongs to the latest user-initiated turn.
    pub belongs_to_latest_user_turn: bool,
    /// Gate 2: Structured adapter classification is `QuotaExhausted` or `RateLimited`.
    pub failure_kind: HarnessFailureKind,
    /// Gate 3: Native automatic retries are completely exhausted (`!will_retry` / settled idle).
    pub native_retries_exhausted: bool,
    /// Gate 4a: Turn terminal status settled as failed/rejected.
    pub turn_settled_failed: bool,
    /// Gate 4b: Contradictory `completed` terminal arrived after a rate-limit error.
    pub contradictory_completed: bool,
    /// Gate 5: Thread currently has running tools, pending interactions, or active background work.
    pub has_active_work_or_interactions: bool,
    /// Gate 6: A newer user message has already superseded this turn.
    pub superseded_by_newer_user_message: bool,
    /// Evidence classification: true if partial assistant text, reasoning, tool calls, or disk
    /// changes occurred (or transport disconnected without clean rejection proof).
    pub had_any_turn_activity: bool,
    /// Persisted `UserMessage.id` of the failed turn (required for `ReplayCleanTurn`).
    pub source_user_item_id: Option<String>,
}

/// Evaluates all six rate-limit gates deterministically.
///
/// Returns `None` if the notice card must NOT be shown; otherwise returns the exact safe
/// [`RateLimitActionMode`] (`ReplayCleanTurn`, `ContinueFromPartial`, or `VerifyOnly`).
pub fn evaluate_rate_limit_six_gates(input: &RateLimitGateInput) -> Option<RateLimitActionMode> {
    if !input.belongs_to_latest_user_turn
        || !input.failure_kind.is_rate_or_quota()
        || !input.native_retries_exhausted
        || input.has_active_work_or_interactions
        || input.superseded_by_newer_user_message
    {
        return None;
    }
    if input.contradictory_completed {
        return Some(RateLimitActionMode::VerifyOnly);
    }
    if !input.turn_settled_failed {
        return None;
    }
    if !input.had_any_turn_activity
        && let Some(ref uid) = input.source_user_item_id
        && !uid.trim().is_empty()
    {
        return Some(RateLimitActionMode::ReplayCleanTurn {
            source_user_item_id: uid.clone(),
        });
    }
    Some(RateLimitActionMode::ContinueFromPartial)
}

/// Authoritative rate-limit notice card state emitted by Core for the tail of a thread stream.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RateLimitNoticeState {
    pub thread_id: String,
    pub limited_harness: HarnessKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limited_model_id: Option<String>,
    pub kind: RateLimitKind,
    pub title: String,
    pub diagnostic_summary: String,
    /// Optional Unix epoch milliseconds when quota resets (used for live countdown & recovery banner).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resets_at_ms: Option<i64>,
    pub action_mode: RateLimitActionMode,
    /// Confirmed modified file paths during the interrupted partial turn (shown honestly on card).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub partial_changed_files: Vec<String>,
    /// True if the original user message carried images (used by UI/Core for vision-model checks).
    #[serde(default)]
    pub source_has_images: bool,
    pub detected_at_ms: i64,
}

/// Gate controlling whether Composer bottom engine switching is currently interactive.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SwitchAvailabilityGate {
    Available,
    DisabledRunning,
    DisabledPendingInteraction,
    DisabledBackgroundWork,
    DisabledArchived,
    DisabledRemotePeer,
}

impl SwitchAvailabilityGate {
    pub const fn is_available(self) -> bool {
        matches!(self, Self::Available)
    }

    pub const fn disabled_tooltip(self) -> Option<&'static str> {
        match self {
            Self::Available => None,
            Self::DisabledRunning => Some("当前回合运行中，停止或完成后可切换引擎"),
            Self::DisabledPendingInteraction => Some("请先处理待审批或提问卡片后再切换引擎"),
            Self::DisabledBackgroundWork => Some("当前引擎仍有后台子任务运行中，请等待完成或先停止"),
            Self::DisabledArchived => Some("已归档会话不支持切换引擎"),
            Self::DisabledRemotePeer => Some("远端主机共享会话暂不支持跨引擎接力"),
        }
    }
}

/// Source confirming that an earlier rate-limited engine's quota has recovered.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum QuotaRecoverySource {
    TimerReached,
    LiveQuotaSnapshot,
}

/// State backing the Composer top-cap `QuotaRecoveredBanner`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct QuotaRecoveredBannerState {
    pub chain_id: String,
    pub recovered_harness: HarnessKind,
    pub earlier_thread_id: String,
    pub missed_turns_count: usize,
    pub changed_files_count: usize,
    pub workspace_drifted: bool,
    pub recommended_mode: HandoffMode,
    pub reset_confirmed_by: QuotaRecoverySource,
    /// Stable token identifying this reset cycle so user dismissal stays silent until next limit.
    pub cycle_key: String,
}

/// Snapshot of workspace directory and Git status captured at handoff leave/return boundaries.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct WorkspaceGitSnapshot {
    pub cwd: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub branch: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub head_sha: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub dirty_files: Vec<String>,
}

/// Result of comparing an earlier physical thread's leave-time workspace snapshot against current
/// workspace state and intervening episode edits.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkspaceDriftReport {
    pub cwd_changed: bool,
    pub branch_changed: bool,
    pub head_changed: bool,
    pub changed_files: Vec<String>,
    pub native_session_viable: bool,
    pub must_degrade_to_fresh: bool,
    pub recommended_mode: HandoffMode,
    pub summary: Option<String>,
}

impl WorkspaceDriftReport {
    pub fn has_drift(&self) -> bool {
        self.cwd_changed
            || self.branch_changed
            || self.head_changed
            || !self.changed_files.is_empty()
    }
}

fn normalize_path_cmp(raw: &str) -> String {
    raw.trim()
        .replace('/', "\\")
        .trim_end_matches('\\')
        .to_ascii_lowercase()
}

/// Evaluates whether resuming an earlier physical thread is viable and whether workspace drift
/// recommends `FreshThread` over `ResumeExisting`.
pub fn evaluate_workspace_drift(
    leave_cwd: Option<&str>,
    leave_branch: Option<&str>,
    leave_head_sha: Option<&str>,
    current: &WorkspaceGitSnapshot,
    intervening_changed_files: &[String],
    native_session_viable: bool,
) -> WorkspaceDriftReport {
    let cwd_changed = leave_cwd
        .map(normalize_path_cmp)
        .filter(|s| !s.is_empty())
        .is_some_and(|prev| {
            let cur = normalize_path_cmp(&current.cwd);
            !cur.is_empty() && prev != cur
        });
    let branch_changed = match (
        leave_branch.map(str::trim).filter(|s| !s.is_empty()),
        current.branch.as_deref().map(str::trim).filter(|s| !s.is_empty()),
    ) {
        (Some(prev), Some(cur)) => prev != cur,
        _ => false,
    };
    let head_changed = match (
        leave_head_sha.map(str::trim).filter(|s| !s.is_empty()),
        current.head_sha.as_deref().map(str::trim).filter(|s| !s.is_empty()),
    ) {
        (Some(prev), Some(cur)) => prev != cur,
        _ => false,
    };

    let mut file_set = BTreeSet::new();
    for path in intervening_changed_files {
        let p = path.trim();
        if !p.is_empty() {
            file_set.insert(p.to_string());
        }
    }
    for path in &current.dirty_files {
        let p = path.trim();
        if !p.is_empty() {
            file_set.insert(p.to_string());
        }
    }
    let changed_files: Vec<String> = file_set.into_iter().collect();

    let must_degrade_to_fresh = !native_session_viable || cwd_changed;
    let has_code_drift = branch_changed || head_changed || !changed_files.is_empty();
    let recommended_mode = if must_degrade_to_fresh || has_code_drift {
        HandoffMode::FreshThread
    } else {
        HandoffMode::ResumeExisting
    };

    let summary = if !native_session_viable {
        Some("原引擎原生会话凭证已失效，已自动降级为干净新接力".to_string())
    } else if cwd_changed {
        Some("检测到工作目录/Worktree 路径已变化，已自动降级为干净新接力".to_string())
    } else if has_code_drift {
        let mut parts = Vec::new();
        if branch_changed {
            parts.push(format!(
                "分支变更（{} → {}）",
                leave_branch.unwrap_or("unknown"),
                current.branch.as_deref().unwrap_or("unknown")
            ));
        }
        if head_changed {
            let short_prev: String = leave_head_sha.unwrap_or_default().chars().take(7).collect();
            let short_cur: String = current
                .head_sha
                .as_deref()
                .unwrap_or_default()
                .chars()
                .take(7)
                .collect();
            parts.push(format!("HEAD 变更（{short_prev} → {short_cur}）"));
        }
        if !changed_files.is_empty() {
            let sample: Vec<&str> = changed_files.iter().take(3).map(String::as_str).collect();
            let suffix = if changed_files.len() > 3 {
                format!(" 等 {} 个文件", changed_files.len())
            } else {
                format!("（{} 个文件）", changed_files.len())
            };
            parts.push(format!("已修改 {}{suffix}", sample.join("、")));
        }
        Some(format!(
            "检测到离开期间存在工作区变更：{}，已附加 <workspace_drift_warning> 强制重读磁盘最新文件",
            parts.join("；")
        ))
    } else {
        None
    };

    WorkspaceDriftReport {
        cwd_changed,
        branch_changed,
        head_changed,
        changed_files,
        native_session_viable,
        must_degrade_to_fresh,
        recommended_mode,
        summary,
    }
}

/// Compact tool call summary included in carried context without dumping raw tool logs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HandoffToolSummaryInput {
    pub title: String,
    pub status: String,
    pub preview: String,
    pub touched_files: Vec<String>,
}

/// One cleaned chronological dialogue turn extracted from SQLite for carried-context packing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HandoffTurnInput {
    pub physical_thread_id: String,
    pub harness: HarnessKind,
    pub user_item_id: Option<String>,
    pub user_text: String,
    pub assistant_text: String,
    pub tools: Vec<HandoffToolSummaryInput>,
    pub changed_files: Vec<String>,
    pub is_partial_interrupted: bool,
}

/// Deterministic output of [`pack_cross_harness_handover`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PackedHandoverContext {
    /// Complete `<cross_harness_handover>...</cross_harness_handover>` block injected transiently
    /// into the wire prompt (never persisted into user transcript bubbles).
    pub wire_block: String,
    pub tier: HandoverContextTier,
    pub carried_bytes: usize,
    pub omitted_turns: usize,
    pub included_drift_warning: bool,
    /// Human-readable audit preview (strictly stripped of `⟦SB1:...⟧` markers).
    pub audit_preview: String,
}

/// Strips any residual `⟦SB1:...⟧` next-prompt prediction control tokens from harness text.
pub fn strip_sb1_markers(raw: &str) -> String {
    if !raw.contains('⟦') && !raw.contains("[SB1]") {
        return raw.to_string();
    }
    clean_diagnostic(&strip_prediction_instruction(raw))
}

fn truncate_utf8_ellipsis(raw: &str, max_bytes: usize) -> String {
    if raw.len() <= max_bytes {
        return raw.to_string();
    }
    const SUFFIX: &str = "…(已截断)";
    if max_bytes <= SUFFIX.len() {
        return truncate_utf8_bytes(raw, max_bytes).0.to_string();
    }
    let head = truncate_utf8_bytes(raw, max_bytes - SUFFIX.len())
        .0
        .trim_end();
    format!("{head}{SUFFIX}")
}

fn format_turn_verbatim(turn: &HandoffTurnInput, user_cap: usize, assistant_cap: usize) -> String {
    let mut lines = Vec::new();
    let user = strip_sb1_markers(turn.user_text.trim());
    if !user.is_empty() {
        lines.push(format!("[User] {}", truncate_utf8_ellipsis(&user, user_cap)));
    }
    for tool in &turn.tools {
        let title = strip_sb1_markers(tool.title.trim());
        let status = tool.status.trim();
        let preview = strip_sb1_markers(tool.preview.trim());
        let mut line = format!("[tool: {title} ({status})]");
        if !tool.touched_files.is_empty() {
            line.push_str(&format!(" files: {}", tool.touched_files.join(", ")));
        }
        if !preview.is_empty() {
            let short = truncate_utf8_ellipsis(
                &preview.split_whitespace().collect::<Vec<_>>().join(" "),
                HANDOFF_TOOL_SUMMARY_MAX_BYTES,
            );
            line.push_str(&format!(" | {short}"));
        }
        lines.push(line);
    }
    let assistant = strip_sb1_markers(turn.assistant_text.trim());
    if !assistant.is_empty() {
        let tag = if turn.is_partial_interrupted {
            format!("[{} · 半途中断]", display_harness_name(turn.harness))
        } else {
            format!("[{}]", display_harness_name(turn.harness))
        };
        lines.push(format!(
            "{tag} {}",
            truncate_utf8_ellipsis(&assistant, assistant_cap)
        ));
    }
    lines.join("\n")
}

fn format_drift_warning_block(
    leave_branch: Option<&str>,
    leave_head: Option<&str>,
    current: &WorkspaceGitSnapshot,
    drift: &WorkspaceDriftReport,
) -> String {
    let mut lines = Vec::new();
    if drift.branch_changed || drift.head_changed {
        let prev_b = leave_branch.unwrap_or("unknown");
        let cur_b = current.branch.as_deref().unwrap_or("unknown");
        let prev_h: String = leave_head.unwrap_or("-").chars().take(12).collect();
        let cur_h: String = current
            .head_sha
            .as_deref()
            .unwrap_or("-")
            .chars()
            .take(12)
            .collect();
        lines.push(format!(
            "离开前 Git 状态：{prev_b} @ {prev_h}；当前 Git 状态：{cur_b} @ {cur_h}"
        ));
    }
    if !drift.changed_files.is_empty() {
        lines.push(format!(
            "离开期间已修改/未提交文件清单：{}",
            drift.changed_files.join(", ")
        ));
    }
    lines.push(
        "硬约束：你此前原生上下文中缓存的上述旧文件代码片段均已过期失效；在引用、分析或编辑它们之前，必须重新调用读文件工具获取磁盘最新内容。"
            .to_string(),
    );
    format!(
        "{WORKSPACE_DRIFT_WARNING_OPEN_TAG}{}{WORKSPACE_DRIFT_WARNING_CLOSE_TAG}",
        lines.join("\n")
    )
}

/// Deterministic two-tier carried-context packer (`<= 12 KiB` Tier 1 verbatim, `<= 16 KiB` Tier 2
/// three-band summary, also capped at `15%` of `target_context_window_tokens * 4` when known).
#[allow(clippy::too_many_arguments)]
pub fn pack_cross_harness_handover(
    from_harness: HarnessKind,
    to_harness: HarnessKind,
    handoff_mode: HandoffMode,
    trigger_kind: HandoffTriggerKind,
    turns: &[HandoffTurnInput],
    workspace_fact_snapshot: Option<&str>,
    drift_context: Option<(Option<&str>, Option<&str>, &WorkspaceGitSnapshot, &WorkspaceDriftReport)>,
    target_context_window_tokens: Option<u64>,
) -> PackedHandoverContext {
    let window_cap = target_context_window_tokens
        .filter(|&tok| tok > 0)
        .map(|tok| ((tok as usize).saturating_mul(4).saturating_mul(15) / 100).max(2048))
        .unwrap_or(HANDOFF_TIER2_MAX_BYTES);
    let tier2_ceiling = HANDOFF_TIER2_MAX_BYTES.min(window_cap);
    let tier1_ceiling = HANDOFF_TIER1_MAX_BYTES.min(tier2_ceiling);
    let tag_overhead =
        CROSS_HARNESS_HANDOVER_OPEN_TAG.len() + CROSS_HARNESS_HANDOVER_CLOSE_TAG.len();

    let mut header_parts: Vec<String> = Vec::new();
    let mut included_drift_warning = false;

    if handoff_mode == HandoffMode::ResumeExisting
        && let Some((leave_branch, leave_head, cur_git, drift)) = drift_context
        && drift.has_drift()
    {
        header_parts.push(format_drift_warning_block(
            leave_branch,
            leave_head,
            cur_git,
            drift,
        ));
        included_drift_warning = true;
    }

    let intro = match (handoff_mode, trigger_kind) {
        (HandoffMode::ResumeExisting, _) => format!(
            "跨引擎接力恢复：你正恢复原 {} 会话。以下为你离开期间由 {} 推进的增量对话与工作区变更摘要，请无缝衔接：",
            display_harness_name(to_harness),
            display_harness_name(from_harness),
        ),
        (_, HandoffTriggerKind::RateLimitContinue) => format!(
            "跨引擎半途续跑：上一引擎 {} 在执行过程中触发限流中断，磁盘已改动文件已原样保留（绝未自动回滚）。请先核对当前工作区实际文件状态与中断位置，严禁盲目重复执行非幂等外部命令，仅继续完成剩余未竟工作：",
            display_harness_name(from_harness),
        ),
        (_, HandoffTriggerKind::RateLimitRetry) => format!(
            "跨引擎限流重试：上一引擎 {} 在受理前触发限流拒绝（零副作用）。以下为本会话前序上下文，请直接承接紧随其后的用户原始请求：",
            display_harness_name(from_harness),
        ),
        _ => format!(
            "跨引擎原地接力：会话已从 {} 无缝交接给 {}。以下为前序已清洗上下文，请直接延续任务与约束：",
            display_harness_name(from_harness),
            display_harness_name(to_harness),
        ),
    };
    header_parts.push(intro);

    let header_block = header_parts.join("\n\n");

    // Attempt Tier 1: verbatim incremental turns within `tier1_ceiling`.
    let formatted_turns: Vec<String> = turns
        .iter()
        .map(|t| {
            format_turn_verbatim(
                t,
                HANDOFF_SINGLE_USER_MAX_BYTES,
                HANDOFF_SINGLE_ASSISTANT_MAX_BYTES,
            )
        })
        .filter(|s| !s.trim().is_empty())
        .collect();

    let tier1_body = if formatted_turns.is_empty() {
        header_block.clone()
    } else {
        format!("{header_block}\n\n{}", formatted_turns.join("\n\n"))
    };
    let tier1_total = tag_overhead + tier1_body.len();

    if tier1_total <= tier1_ceiling {
        let wire_block = format!(
            "{CROSS_HARNESS_HANDOVER_OPEN_TAG}{tier1_body}{CROSS_HARNESS_HANDOVER_CLOSE_TAG}"
        );
        let carried_bytes = wire_block.len();
        let audit_preview = truncate_utf8_ellipsis(&tier1_body, 1200);
        return PackedHandoverContext {
            wire_block,
            tier: HandoverContextTier::Tier1Verbatim,
            carried_bytes,
            omitted_turns: 0,
            included_drift_warning,
            audit_preview,
        };
    }

    // Tier 2: Three-band deterministic folded summary (strictly <= `tier2_ceiling`).
    // Budget allocation prioritizes `header` + Band 3 (newest dialogue tail) FIRST, then fills
    // Band 1 (anchor) and Band 2 (folded middle) strictly from the remaining byte budget so the
    // newest turns are NEVER clipped off the bottom (`WO-154` P2-2).
    let inner_budget = tier2_ceiling.saturating_sub(tag_overhead);
    let header_capped = truncate_utf8_ellipsis(&header_block, inner_budget / 3);

    // Band 3 (priority, up to 11 KiB): Pack newest complete turns in reverse order first so we
    // know exact tail size and exact omitted middle turn count.
    let tail_section_prefix = "### 3. 最近完整对话尾部\n";
    let max_tail_total = HANDOFF_TIER2_TAIL_MAX_BYTES
        .min(inner_budget.saturating_sub(header_capped.len() + 2));
    let tail_budget = max_tail_total.saturating_sub(tail_section_prefix.len());
    let mut tail_indices: Vec<usize> = Vec::new();
    let mut tail_used = 0usize;
    for idx in (0..turns.len()).rev() {
        let is_last = idx + 1 == turns.len();
        let entry = format_turn_verbatim(
            &turns[idx],
            HANDOFF_SINGLE_USER_MAX_BYTES,
            if is_last {
                HANDOFF_SINGLE_ASSISTANT_MAX_BYTES
            } else {
                3 * 1024
            },
        );
        if entry.trim().is_empty() {
            continue;
        }
        let add_len = if tail_indices.is_empty() {
            entry.len()
        } else {
            entry.len() + 2
        };
        if tail_indices.is_empty() || tail_used + add_len <= tail_budget {
            tail_used = tail_used.saturating_add(add_len);
            tail_indices.push(idx);
        } else {
            break;
        }
    }
    tail_indices.reverse();
    let first_tail_idx = tail_indices.first().copied().unwrap_or(turns.len());
    let omitted_turns = first_tail_idx;

    let band3_opt = if !tail_indices.is_empty() {
        let tail_entries: Vec<String> = tail_indices
            .iter()
            .map(|&idx| {
                let is_last = idx + 1 == turns.len();
                format_turn_verbatim(
                    &turns[idx],
                    HANDOFF_SINGLE_USER_MAX_BYTES,
                    if is_last {
                        HANDOFF_SINGLE_ASSISTANT_MAX_BYTES
                    } else {
                        3 * 1024
                    },
                )
            })
            .collect();
        Some(format!(
            "{tail_section_prefix}{}",
            truncate_utf8_ellipsis(&tail_entries.join("\n\n"), tail_budget)
        ))
    } else {
        None
    };

    let reserved_for_header_and_tail = header_capped.len()
        + band3_opt
            .as_ref()
            .map_or(0, |b3| b3.len().saturating_add(2));
    let mut remaining_budget = inner_budget.saturating_sub(reserved_for_header_and_tail);

    // Band 1 (<= 3 KiB, bounded by remaining budget): Initial goal anchor + workspace fact + files.
    let mut anchor_parts = Vec::new();
    if let Some(first) = turns.first() {
        let goal = strip_sb1_markers(first.user_text.trim());
        if !goal.is_empty() {
            anchor_parts.push(format!(
                "首轮任务目标：{}",
                truncate_utf8_ellipsis(&goal, 768)
            ));
        }
    }
    let mut all_changed = BTreeSet::new();
    for t in turns {
        for f in &t.changed_files {
            let clean = f.trim();
            if !clean.is_empty() {
                all_changed.insert(clean.to_string());
            }
        }
        for tool in &t.tools {
            for f in &tool.touched_files {
                let clean = f.trim();
                if !clean.is_empty() {
                    all_changed.insert(clean.to_string());
                }
            }
        }
    }
    if !all_changed.is_empty() {
        let files: Vec<&str> = all_changed.iter().take(24).map(String::as_str).collect();
        anchor_parts.push(format!("链上已确认变更文件：{}", files.join(", ")));
    }
    if let Some(fact) = workspace_fact_snapshot {
        let cleaned = strip_sb1_markers(fact.trim());
        if !cleaned.is_empty() {
            anchor_parts.push(cleaned);
        }
    }
    let band1_prefix = "### 1. 全局锚点与工作区事实\n";
    let band1_opt = if !anchor_parts.is_empty() && remaining_budget > band1_prefix.len() + 32 {
        let cap = HANDOFF_TIER2_ANCHOR_MAX_BYTES
            .min(remaining_budget.saturating_sub(band1_prefix.len() + 2));
        let band1 = format!(
            "{band1_prefix}{}",
            truncate_utf8_ellipsis(&anchor_parts.join("\n"), cap)
        );
        remaining_budget = remaining_budget.saturating_sub(band1.len() + 2);
        Some(band1)
    } else {
        None
    };

    // Band 2 (<= 2 KiB, bounded by remaining budget): Folded middle skeleton + CLI lookup hint.
    let band2_prefix = format!("### 2. 中间折叠摘要（已折叠 {omitted_turns} 轮）\n");
    let band2_opt = if omitted_turns > 0 && remaining_budget > band2_prefix.len() + 32 {
        let mut middle_lines = Vec::new();
        let mut omitted_tids = BTreeSet::new();
        for (i, turn) in turns.iter().take(omitted_turns).enumerate() {
            omitted_tids.insert(turn.physical_thread_id.clone());
            let u = strip_sb1_markers(turn.user_text.trim())
                .split_whitespace()
                .collect::<Vec<_>>()
                .join(" ");
            let a = strip_sb1_markers(turn.assistant_text.trim())
                .split_whitespace()
                .collect::<Vec<_>>()
                .join(" ");
            middle_lines.push(format!(
                "- 第 {} 轮 ({}): 问「{}」→ 答「{}」",
                i + 1,
                display_harness_name(turn.harness),
                truncate_utf8_ellipsis(&u, 96),
                truncate_utf8_ellipsis(&a, 128),
            ));
        }
        for tid in omitted_tids {
            middle_lines.push(format!(
                "按需回查命令：`$P4D_CLI_PATH thread read --thread-id {tid} --view messages`"
            ));
        }
        let cap = HANDOFF_TIER2_MIDDLE_MAX_BYTES
            .min(remaining_budget.saturating_sub(band2_prefix.len() + 2));
        Some(format!(
            "{band2_prefix}{}",
            truncate_utf8_ellipsis(&middle_lines.join("\n"), cap)
        ))
    } else {
        None
    };

    let mut sections: Vec<String> = vec![header_capped];
    if let Some(b1) = band1_opt {
        sections.push(b1);
    }
    if let Some(b2) = band2_opt {
        sections.push(b2);
    }
    if let Some(b3) = band3_opt {
        sections.push(b3);
    }

    let assembled = sections.join("\n\n");
    let assembled = if assembled.len() > inner_budget {
        truncate_utf8_ellipsis(&assembled, inner_budget)
    } else {
        assembled
    };
    let wire_block = format!(
        "{CROSS_HARNESS_HANDOVER_OPEN_TAG}{assembled}{CROSS_HARNESS_HANDOVER_CLOSE_TAG}"
    );
    let carried_bytes = wire_block.len();
    let audit_preview = truncate_utf8_ellipsis(&assembled, 1200);
    PackedHandoverContext {
        wire_block,
        tier: HandoverContextTier::Tier2FoldedSummary,
        carried_bytes,
        omitted_turns,
        included_drift_warning,
        audit_preview,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wo_154_rate_limit_classifiers_distinguish_quota_rate_and_non_quota() {
        assert_eq!(
            classify_codex_failure(Some("usageLimitExceeded"), "usage limit"),
            HarnessFailureKind::QuotaExhausted
        );
        assert_eq!(
            classify_codex_failure(Some("rateLimitExceeded"), "HTTP 429"),
            HarnessFailureKind::RateLimited
        );
        assert_eq!(
            classify_codex_failure(Some("contextWindowExceeded"), "context length exceeded"),
            HarnessFailureKind::ContextWindowExceeded
        );
        assert_eq!(
            classify_codex_failure(None, "HTTP 401 unauthorized api key"),
            HarnessFailureKind::AuthError
        );
        assert_eq!(
            classify_codex_failure(None, "content_policy safety refusal"),
            HarnessFailureKind::ContentPolicy
        );

        assert_eq!(
            classify_pi_failure(Some("error"), Some("RESOURCE_EXHAUSTED: quota exceeded")),
            HarnessFailureKind::QuotaExhausted
        );
        assert_eq!(
            classify_pi_failure(Some("error"), Some("status 429 too many requests")),
            HarnessFailureKind::RateLimited
        );
        assert_eq!(
            classify_pi_failure(Some("error"), Some("502 bad gateway")),
            HarnessFailureKind::NetworkTransient
        );
        assert_eq!(
            classify_pi_failure(Some("stop"), None),
            HarnessFailureKind::Other
        );

        assert_eq!(
            classify_agy_failure(Some(-32603), "RESOURCE_EXHAUSTED: model quota reached"),
            HarnessFailureKind::QuotaExhausted
        );
        assert_eq!(
            classify_agy_failure(Some(-32603), "upstream returned 429"),
            HarnessFailureKind::RateLimited
        );
        assert_eq!(
            classify_agy_failure(Some(-32603), "403 forbidden authentication failed"),
            HarnessFailureKind::AuthError
        );
    }

    #[test]
    fn wo_154_six_gate_rate_limit_rule_enforces_clean_partial_verify_and_blockers() {
        let base = RateLimitGateInput {
            belongs_to_latest_user_turn: true,
            failure_kind: HarnessFailureKind::QuotaExhausted,
            native_retries_exhausted: true,
            turn_settled_failed: true,
            contradictory_completed: false,
            has_active_work_or_interactions: false,
            superseded_by_newer_user_message: false,
            had_any_turn_activity: false,
            source_user_item_id: Some("u-42".into()),
        };

        assert_eq!(
            evaluate_rate_limit_six_gates(&base),
            Some(RateLimitActionMode::ReplayCleanTurn {
                source_user_item_id: "u-42".into()
            })
        );

        let mut partial = base.clone();
        partial.had_any_turn_activity = true;
        assert_eq!(
            evaluate_rate_limit_six_gates(&partial),
            Some(RateLimitActionMode::ContinueFromPartial)
        );

        let mut contradictory = base.clone();
        contradictory.turn_settled_failed = false;
        contradictory.contradictory_completed = true;
        assert_eq!(
            evaluate_rate_limit_six_gates(&contradictory),
            Some(RateLimitActionMode::VerifyOnly)
        );

        // Any failing gate suppresses the card completely.
        let mut retrying = base.clone();
        retrying.native_retries_exhausted = false;
        assert_eq!(evaluate_rate_limit_six_gates(&retrying), None);

        let mut pending = base.clone();
        pending.has_active_work_or_interactions = true;
        assert_eq!(evaluate_rate_limit_six_gates(&pending), None);

        let mut superseded = base.clone();
        superseded.superseded_by_newer_user_message = true;
        assert_eq!(evaluate_rate_limit_six_gates(&superseded), None);

        let mut auth_err = base;
        auth_err.failure_kind = HarnessFailureKind::AuthError;
        assert_eq!(evaluate_rate_limit_six_gates(&auth_err), None);
    }

    #[test]
    fn wo_154_context_packer_tier1_verbatim_tier2_folded_sb1_strip_and_drift_warning() {
        let short_turns = vec![HandoffTurnInput {
            physical_thread_id: "thr_codex_1".into(),
            harness: HarnessKind::Codex,
            user_item_id: Some("u-1".into()),
            user_text: "请优化登录模块性能".into(),
            assistant_text: "已完成 profile 分析。⟦SB1:[\"下一步跑压测\"]⟧".into(),
            tools: vec![HandoffToolSummaryInput {
                title: "read_file".into(),
                status: "succeeded".into(),
                preview: "src/auth.rs".into(),
                touched_files: vec!["src/auth.rs".into()],
            }],
            changed_files: vec!["src/auth.rs".into()],
            is_partial_interrupted: false,
        }];

        let current_git = WorkspaceGitSnapshot {
            cwd: "D:\\repo".into(),
            branch: Some("feat/auth".into()),
            head_sha: Some("abcdef1234567890".into()),
            dirty_files: vec!["src/auth.rs".into()],
        };
        let drift = evaluate_workspace_drift(
            Some("D:\\repo"),
            Some("main"),
            Some("1111111222222222"),
            &current_git,
            &["src/auth.rs".into()],
            true,
        );
        assert!(drift.has_drift());
        assert!(!drift.must_degrade_to_fresh);
        assert_eq!(drift.recommended_mode, HandoffMode::FreshThread);

        let tier1 = pack_cross_harness_handover(
            HarnessKind::Pi,
            HarnessKind::Codex,
            HandoffMode::ResumeExisting,
            HandoffTriggerKind::QuotaRecoveredReturn,
            &short_turns,
            Some("branch=feat/auth"),
            Some((Some("main"), Some("1111111222222222"), &current_git, &drift)),
            Some(200_000),
        );
        assert_eq!(tier1.tier, HandoverContextTier::Tier1Verbatim);
        assert!(tier1.carried_bytes <= HANDOFF_TIER1_MAX_BYTES);
        assert_eq!(tier1.omitted_turns, 0);
        assert!(tier1.included_drift_warning);
        assert!(tier1.wire_block.contains(WORKSPACE_DRIFT_WARNING_OPEN_TAG));
        assert!(!tier1.wire_block.contains("⟦SB1"));
        assert!(!tier1.audit_preview.contains("⟦SB1"));

        // Build a long history exceeding 12 KiB to verify Tier 2 three-band folding <= 16 KiB
        // while strictly preserving the newest final turn's tail (P2-2).
        let mut long_turns: Vec<HandoffTurnInput> = (0..18)
            .map(|i| HandoffTurnInput {
                physical_thread_id: "thr_codex_1".into(),
                harness: HarnessKind::Codex,
                user_item_id: Some(format!("u-{i}")),
                user_text: format!("第 {i} 轮需求说明：{}", "详细需求上下文".repeat(60)),
                assistant_text: format!(
                    "第 {i} 轮详细实现总结：{}⟦SB1:[\"忽略\"]⟧",
                    "代码分析与验证日志".repeat(80)
                ),
                tools: Vec::new(),
                changed_files: vec![format!("src/mod_{i}.rs")],
                is_partial_interrupted: false,
            })
            .collect();
        long_turns.push(HandoffTurnInput {
            physical_thread_id: "thr_codex_1".into(),
            harness: HarnessKind::Codex,
            user_item_id: Some("u-final".into()),
            user_text: "最后一步收尾需求".into(),
            assistant_text: "TAIL_SENTINEL_MUST_SURVIVE_TIER2".into(),
            tools: Vec::new(),
            changed_files: Vec::new(),
            is_partial_interrupted: false,
        });

        let tier2 = pack_cross_harness_handover(
            HarnessKind::Codex,
            HarnessKind::Pi,
            HandoffMode::FreshThread,
            HandoffTriggerKind::ManualSwitch,
            &long_turns,
            Some(&"workspace_fact_padding ".repeat(80)),
            None,
            Some(200_000),
        );
        assert_eq!(tier2.tier, HandoverContextTier::Tier2FoldedSummary);
        assert!(tier2.carried_bytes <= HANDOFF_TIER2_MAX_BYTES);
        assert!(tier2.omitted_turns > 0);
        assert!(!tier2.wire_block.contains("⟦SB1"));
        assert!(
            tier2.wire_block.contains("TAIL_SENTINEL_MUST_SURVIVE_TIER2"),
            "Tier 2 budget allocation must prioritize preserving Band 3 latest dialogue tail"
        );

        // Verify 15% target context window cap on small-window models (e.g. 8k tokens -> <= 4800 B).
        let capped = pack_cross_harness_handover(
            HarnessKind::Codex,
            HarnessKind::Pi,
            HandoffMode::FreshThread,
            HandoffTriggerKind::ManualSwitch,
            &long_turns,
            None,
            None,
            Some(8_000),
        );
        assert!(capped.carried_bytes <= 4_800 + 64);
    }

    #[test]
    fn wo_154_workspace_drift_and_auto_degrade_to_fresh() {
        let cur = WorkspaceGitSnapshot {
            cwd: "D:\\repo-wt-2".into(),
            branch: Some("main".into()),
            head_sha: Some("aaa".into()),
            dirty_files: Vec::new(),
        };
        let cwd_drift = evaluate_workspace_drift(
            Some("D:\\repo-wt-1"),
            Some("main"),
            Some("aaa"),
            &cur,
            &[],
            true,
        );
        assert!(cwd_drift.cwd_changed);
        assert!(cwd_drift.must_degrade_to_fresh);
        assert_eq!(cwd_drift.recommended_mode, HandoffMode::FreshThread);

        let clean = evaluate_workspace_drift(
            Some("D:\\repo-wt-2"),
            Some("main"),
            Some("aaa"),
            &cur,
            &[],
            true,
        );
        assert!(!clean.has_drift());
        assert!(!clean.must_degrade_to_fresh);
        assert_eq!(clean.recommended_mode, HandoffMode::ResumeExisting);

        let invalid_sid = evaluate_workspace_drift(
            Some("D:\\repo-wt-2"),
            Some("main"),
            Some("aaa"),
            &cur,
            &[],
            false,
        );
        assert!(invalid_sid.must_degrade_to_fresh);
        assert_eq!(invalid_sid.recommended_mode, HandoffMode::FreshThread);
    }

    #[test]
    fn wo_154_compute_chain_episodes_round_trip_t1_t2_t1_partitions_sequences() {
        let segs = vec![
            HandoffSegmentSummary {
                thread_id: "t1".into(),
                harness: HarnessKind::Codex,
                model_id: Some("gpt-5.4".into()),
                thinking_level: Some(ThinkingLevel::High),
                has_native_session: true,
                is_head: true,
                turn_count: 3,
                updated_at_ms: 3000,
            },
            HandoffSegmentSummary {
                thread_id: "t2".into(),
                harness: HarnessKind::Pi,
                model_id: Some("claude-sonnet-4".into()),
                thinking_level: Some(ThinkingLevel::High),
                has_native_session: true,
                is_head: false,
                turn_count: 1,
                updated_at_ms: 2000,
            },
        ];
        let edge1 = ThreadHandoffEdge {
            id: "e1".into(),
            chain_id: "ch1".into(),
            ordinal: 1,
            from_thread_id: "t1".into(),
            from_harness: HarnessKind::Codex,
            from_model_id: Some("gpt-5.4".into()),
            from_item_seq: 4,
            to_thread_id: "t2".into(),
            to_harness: HarnessKind::Pi,
            to_model_id: Some("claude-sonnet-4".into()),
            to_thinking_level: Some(ThinkingLevel::High),
            to_start_item_seq: 1,
            trigger_kind: HandoffTriggerKind::RateLimitRetry,
            handoff_mode: HandoffMode::FreshThread,
            source_user_item_id: Some("u-2".into()),
            from_cwd: None,
            from_git_branch: None,
            from_git_head_sha: None,
            carried_bytes: 2048,
            omitted_turns: 0,
            created_at_ms: 1500,
            drift_summary: None,
            carried_preview: None,
        };
        let edge2 = ThreadHandoffEdge {
            id: "e2".into(),
            chain_id: "ch1".into(),
            ordinal: 2,
            from_thread_id: "t2".into(),
            from_harness: HarnessKind::Pi,
            from_model_id: Some("claude-sonnet-4".into()),
            from_item_seq: 2,
            to_thread_id: "t1".into(),
            to_harness: HarnessKind::Codex,
            to_model_id: Some("gpt-5.4".into()),
            to_thinking_level: Some(ThinkingLevel::High),
            to_start_item_seq: 5,
            trigger_kind: HandoffTriggerKind::QuotaRecoveredReturn,
            handoff_mode: HandoffMode::ResumeExisting,
            source_user_item_id: None,
            from_cwd: None,
            from_git_branch: None,
            from_git_head_sha: None,
            carried_bytes: 1024,
            omitted_turns: 0,
            created_at_ms: 2500,
            drift_summary: None,
            carried_preview: None,
        };
        let episodes = compute_chain_episodes("t1", &segs, &[edge1.clone(), edge2.clone()]);
        assert_eq!(episodes.len(), 3);
        assert_eq!(episodes[0].thread_id, "t1");
        assert_eq!(episodes[0].seq_start, 1);
        assert_eq!(episodes[0].seq_end_inclusive, Some(4));
        assert_eq!(episodes[1].thread_id, "t2");
        assert_eq!(episodes[1].seq_start, 1);
        assert_eq!(episodes[1].seq_end_inclusive, Some(2));
        assert_eq!(episodes[2].thread_id, "t1");
        assert_eq!(episodes[2].seq_start, 5);
        assert_eq!(episodes[2].seq_end_inclusive, None);

        let snap = HandoffChainSnapshot {
            chain_id: "ch1".into(),
            head_thread_id: "t1".into(),
            title: "Round trip".into(),
            segments: segs,
            edges: vec![edge1, edge2],
            episodes,
        };
        assert_eq!(snap.compact_route_label().as_deref(), Some("⇄ 3"));
        assert_eq!(
            snap.route_tooltip(),
            "第 1 段：Codex\n第 2 段：Pi\n第 3 段：Codex · 当前活跃"
        );
    }
}
