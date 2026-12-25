//! Independent message-annotation preflight review slot (`PREFLIGHT_SLOT_MESSAGE_ANNOTATIONS`,
//! `WO-210`, `WO-200 §2.2`, `DISPATCH.md §4`).
//!
//! Strictly coexists with `211`'s sibling Diff annotation preflight slot inside
//! [`crate::contracts::CompositePreflightReviewPort`] without overwriting any sibling slot:
//! - Missing message page (`thread.has_more_history()`) -> triggers bounded older page load via
//!   `UiIntent::DispatchCore` (routed through `PageCoordinatorState` single-flight coordination)
//!   and returns `PreflightReviewOutcome::NeedPage`, recording a pending continuation entry.
//!   When older pages arrive, automatically continues loading across 2+ pages up to
//!   [`MAX_PREFLIGHT_PAGE_STEPS`] until the target item becomes resident or history is exhausted,
//!   then emits [`PreflightRevalidateNotice`] (`source_slot = PREFLIGHT_SLOT_MESSAGE_ANNOTATIONS`)
//!   so `208` revalidates its immutable send snapshot once (`P1-2`, `P2-1`).
//! - Source text mismatch across BOTH single-span AND cross-message `extra_ranges` annotations ->
//!   returns `PreflightReviewOutcome::StaleLocked` carrying every mismatched `stale_annotation_ids`
//!   (`P1-3`).
//! - Corrupted anchor (`source_start >= source_end`, empty target, streaming target, missing/wrong
//!   thread owner, or permanently missing item when no older history exists) -> fail-closed
//!   `PreflightReviewOutcome::Blocked`.

use std::rc::Rc;

use workbench_core::command::UiCommand;
use workbench_core::model::{DEFAULT_TRANSCRIPT_PAGE_SIZE, DraftAnnotation, TranscriptItem};

use crate::contracts::ports::is_known_synthetic_quote_annotation;
use crate::contracts::{
    PREFLIGHT_SLOT_MESSAGE_ANNOTATIONS, PageConsumer, PreflightRevalidateNotice,
    PreflightReviewOutcome, PreflightReviewPort, PreflightReviewRequest, UiIntent,
    is_diff_annotation,
};
use crate::store::{PageDirection, UiStore};

use super::MessageExtrasController;

/// Target item ID used by `/btw` side-explanation conclusion citations (`212`).
pub const BTW_CONCLUSION_TARGET_ID: &str = "workbench-btw-conclusion";

/// Hard upper bound on automatic older-page continuation steps per preflight `NeedPage` request
/// to guarantee bounded termination and zero infinite loops (`P1-2`, `P2-01`).
pub const MAX_PREFLIGHT_PAGE_STEPS: u16 = 32;

const MAX_TRACKED_PREFLIGHT_BUDGETS: usize = 64;

/// Stable submission budget identity carried across `NeedPage` revalidations so cumulative page
/// steps NEVER reset to 0 for the same submission request (`P2-01`).
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct PreflightBudgetKey {
    pub request_id: u64,
    pub draft_key: String,
    pub draft_version: u64,
}

impl PreflightBudgetKey {
    pub fn from_request(req: &PreflightReviewRequest) -> Self {
        Self {
            request_id: req.request_id,
            draft_key: req.draft_key.clone(),
            draft_version: req.draft_version,
        }
    }

    pub fn from_pending(pending: &PendingMessagePreflight) -> Self {
        Self {
            request_id: pending.request_id,
            draft_key: pending.draft_key.clone(),
            draft_version: pending.draft_version,
        }
    }
}

/// Terminal stop reason latched when a `NeedPage` continuation hits a hard bound (`P2-01`, `P1-2`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PreflightPaginationTerminal {
    BudgetExhausted { pages_loaded: u16 },
    CursorStalled { cursor: Option<i64> },
    NoMoreHistory,
    PageLoadFailed { message: String },
}

impl PreflightPaginationTerminal {
    pub fn blocked_reason(&self, missing_item_id: &str) -> String {
        match self {
            Self::BudgetExhausted { pages_loaded } => format!(
                "批注目标消息（{missing_item_id}）补页已达上限（{pages_loaded}/{MAX_PREFLIGHT_PAGE_STEPS} 页），仍未找到目标消息，已阻止发送"
            ),
            Self::CursorStalled { .. } => format!(
                "批注目标消息（{missing_item_id}）补页游标未推进，无法继续加载历史，已阻止发送"
            ),
            Self::NoMoreHistory => {
                format!("已加载全部历史消息，仍未找到批注目标消息（{missing_item_id}），已阻止发送")
            }
            Self::PageLoadFailed { message } => {
                let detail = message.trim();
                if detail.is_empty() {
                    format!("批注目标消息（{missing_item_id}）历史补页失败，已阻止发送，请重试")
                } else {
                    format!(
                        "批注目标消息（{missing_item_id}）历史补页失败（{detail}），已阻止发送，请重试"
                    )
                }
            }
        }
    }
}

/// Classifies the `CoreEvent` driving [`notify_preflight_page_loaded`] (`P2-1`).
///
/// Only [`Self::OlderPageReply`] may advance pagination budgets or latch `CursorStalled`;
/// [`Self::PassiveRefresh`] performs strictly read-only residency checks so unrelated tail/newer/
/// resync events NEVER falsely lock a draft into `Blocked`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PreflightPageEventKind {
    OlderPageReply,
    PassiveRefresh,
    ThreadClosed,
}

/// Cumulative per-submission pagination budget & terminal latch persisted across revalidations (`P2-01`).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PreflightPaginationBudget {
    pub pages_loaded: u16,
    pub last_requested_cursor: Option<i64>,
    pub terminal: Option<PreflightPaginationTerminal>,
}

/// Pending `NeedPage` continuation tracked by `210` so `OlderTranscriptPageLoaded` /
/// `RemoteThreadResynced` automatically steps across multiple pages and emits
/// [`PreflightRevalidateNotice`] back to `208` once resolved or exhausted (`P1-2`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PendingMessagePreflight {
    pub request_id: u64,
    pub draft_key: String,
    pub draft_version: u64,
    pub host_id: Option<String>,
    pub shared_workspace_id: Option<String>,
    pub thread_id: String,
    pub missing_item_id: String,
    pub pages_loaded: u16,
    pub last_requested_cursor: Option<i64>,
    /// Last `(generation, cursor_seq)` consumed from `ui.page_outcomes` to prevent duplicate
    /// budget advancement if the same outcome is ever re-delivered (`B01`).
    pub last_consumed_outcome: Option<(u64, i64)>,
    /// True when `ui.preflight_context(request_id)` was present at registration time (`N01`).
    pub tracked_in_store_context: bool,
}

/// Reachability classification for a single message annotation (`GPUI annotations.rs` 1:1).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MessageAnnotationCheck {
    Ready,
    NeedPage,
    Stale,
    Blocked(&'static str),
}

/// Independent [`PreflightReviewPort`] implementation registered under
/// [`PREFLIGHT_SLOT_MESSAGE_ANNOTATIONS`] in `features/message_extras::install(cx)`.
pub struct MessageAnnotationPreflightReviewer {
    ctrl: Rc<MessageExtrasController>,
}

impl MessageAnnotationPreflightReviewer {
    pub fn new(ctrl: Rc<MessageExtrasController>) -> Self {
        Self { ctrl }
    }
}

impl PreflightReviewPort for MessageAnnotationPreflightReviewer {
    fn review_before_submit(
        &self,
        ui: &UiStore,
        request: &PreflightReviewRequest,
    ) -> PreflightReviewOutcome {
        review_message_annotations(ui, &self.ctrl, request)
    }
}

/// Evaluates all non-Diff annotations in `request` against the target thread's resident transcript.
pub fn review_message_annotations(
    ui: &UiStore,
    ctrl: &MessageExtrasController,
    request: &PreflightReviewRequest,
) -> PreflightReviewOutcome {
    let msg_anns: Vec<&DraftAnnotation> = request
        .annotations
        .iter()
        .filter(|ann| !is_diff_annotation(ann))
        .collect();
    if msg_anns.is_empty() {
        return PreflightReviewOutcome::Ready;
    }

    // Validate basic structural integrity of every non-Diff annotation first (fail-closed).
    let mut transcript_anns: Vec<&DraftAnnotation> = Vec::new();
    for ann in &msg_anns {
        if ann.id.trim().is_empty() || ann.target_item_id.trim().is_empty() {
            return PreflightReviewOutcome::Blocked {
                reason: "批注锚点损坏：缺少有效的批注 ID 或目标消息 ID".to_owned(),
            };
        }
        if ann.source_start >= ann.source_end || ann.quote.trim().is_empty() {
            return PreflightReviewOutcome::Blocked {
                reason: format!("批注 {} 锚点区间损坏或摘录为空，已阻止发送", ann.id),
            };
        }
        for (span_tid, span_range) in ann.all_spans() {
            if span_tid.trim().is_empty() || span_range.start >= span_range.end {
                return PreflightReviewOutcome::Blocked {
                    reason: format!("批注 {} 包含损坏的跨消息区间，已阻止发送", ann.id),
                };
            }
        }
        // P1-02: recognize known structurally sound synthetic quotes (`btw-conclusion`,
        // `workbench-btw-conclusion`, `scratchpad-note`, valid `file-preview:*`) across BOTH
        // brand-new sessions (no `thread_id`) and existing threads. Unknown target IDs or
        // malformed spans remain fail-closed and proceed into strict transcript verification.
        if is_known_synthetic_quote_annotation(ann) {
            continue;
        }
        transcript_anns.push(*ann);
    }

    let budget_key = PreflightBudgetKey::from_request(request);

    if transcript_anns.is_empty() {
        ctrl.clear_preflight_tracking(&budget_key);
        return PreflightReviewOutcome::Ready;
    }

    let Some(target_thread_id) = request
        .thread_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    else {
        return PreflightReviewOutcome::Blocked {
            reason: "消息批注缺少归属会话 ID，无法校验目标消息归属".to_owned(),
        };
    };

    let (thread_snapshot, remote_shared_ws) = {
        let model = ui.model.borrow();
        if let Some(ref host_id) = request.host_id {
            match model.active_remote_thread.as_ref() {
                Some(r) if r.host_id == *host_id && r.summary.thread_id == target_thread_id => {
                    (Some(r.thread.clone()), Some(r.shared_workspace_id.clone()))
                }
                _ => (None, None),
            }
        } else {
            if model.is_thread_archived(target_thread_id) {
                return PreflightReviewOutcome::Blocked {
                    reason: "归档会话不支持提交带消息批注的草稿".to_owned(),
                };
            }
            let local = model
                .threads
                .iter()
                .find(|t| t.id == target_thread_id)
                .cloned();
            (local, None)
        }
    };

    let Some(thread) = thread_snapshot else {
        return PreflightReviewOutcome::Blocked {
            reason: format!(
                "批注归属会话不匹配或未加载（{}），已阻止发送",
                target_thread_id
            ),
        };
    };

    let mut stale_ids: Vec<String> = Vec::new();
    let mut missing_item_for_page: Option<String> = None;

    for ann in &transcript_anns {
        let mut span_slices: Vec<&str> = Vec::new();
        let mut span_missing = false;
        let mut span_stale = false;

        for (span_tid, span_range) in ann.all_spans() {
            let Some(target_item) = thread.transcript.iter().find(|it| it.id() == span_tid) else {
                if thread.has_more_history() {
                    if missing_item_for_page.is_none() {
                        missing_item_for_page = Some(span_tid.to_owned());
                    }
                    span_missing = true;
                    continue;
                }
                return PreflightReviewOutcome::Blocked {
                    reason: format!(
                        "批注 {} 指向的目标消息（{span_tid}）在当前会话中不存在或归属不符",
                        ann.id
                    ),
                };
            };

            let raw_content = match target_item {
                TranscriptItem::UserMessage { content, .. } => content.as_str(),
                TranscriptItem::AssistantMessage {
                    content,
                    is_streaming,
                    ..
                } => {
                    if *is_streaming {
                        return PreflightReviewOutcome::Blocked {
                            reason: format!(
                                "批注 {} 指向的消息（{span_tid}）仍在流式输出中，请等待完成",
                                ann.id
                            ),
                        };
                    }
                    content.as_str()
                }
                _ => {
                    return PreflightReviewOutcome::Blocked {
                        reason: format!(
                            "批注 {} 指向的条目（{span_tid}）不是可批注的正文消息",
                            ann.id
                        ),
                    };
                }
            };

            if span_range.end > raw_content.len()
                || !raw_content.is_char_boundary(span_range.start)
                || !raw_content.is_char_boundary(span_range.end)
            {
                span_stale = true;
                continue;
            }

            let raw_slice = &raw_content[span_range];
            if raw_slice.trim().is_empty() {
                span_stale = true;
                continue;
            }
            span_slices.push(raw_slice);
        }

        if span_stale {
            if !stale_ids.contains(&ann.id) {
                stale_ids.push(ann.id.clone());
            }
            continue;
        }

        // P1-3: validate source text against `ann.quote` for BOTH single-span AND multi-span
        // (`extra_ranges` non-empty) annotations once all spans are resident.
        if !span_missing && !source_spans_match_quote(&span_slices, &ann.quote) {
            if !stale_ids.contains(&ann.id) {
                stale_ids.push(ann.id.clone());
            }
        }
    }

    // Priority matches `merge_preflight_outcomes`: StaleLocked > NeedPage > Ready.
    if !stale_ids.is_empty() {
        ctrl.clear_preflight_tracking(&budget_key);
        return PreflightReviewOutcome::StaleLocked {
            request_id: request.request_id,
            stale_annotation_ids: stale_ids.clone(),
            reason: format!(
                "有 {} 条消息批注与原文不再匹配（{}），已锁定发送，请重新绑定或删除",
                stale_ids.len(),
                stale_ids.join(", ")
            ),
        };
    }

    if let Some(missing_item_id) = missing_item_for_page {
        let cursor = thread.earliest_loaded_seq;
        let existing_budget = ctrl.preflight_budgets.borrow().get(&budget_key).cloned();

        // P2-01: if a prior continuation pass for this exact submission already reached a
        // terminal bound (32-page cap, stalled cursor, or exhausted history), transition
        // deterministically to `Blocked` instead of resetting budget or looping forever.
        if let Some(ref b) = existing_budget
            && let Some(ref terminal) = b.terminal
        {
            ctrl.clear_preflight_tracking(&budget_key);
            return PreflightReviewOutcome::Blocked {
                reason: terminal.blocked_reason(&missing_item_id),
            };
        }

        let Some(before_seq) = cursor else {
            ctrl.record_preflight_budget(
                budget_key.clone(),
                PreflightPaginationBudget {
                    pages_loaded: existing_budget.as_ref().map_or(0, |b| b.pages_loaded),
                    last_requested_cursor: None,
                    terminal: Some(PreflightPaginationTerminal::CursorStalled { cursor: None }),
                },
            );
            ctrl.clear_preflight_tracking(&budget_key);
            return PreflightReviewOutcome::Blocked {
                reason: PreflightPaginationTerminal::CursorStalled { cursor: None }
                    .blocked_reason(&missing_item_id),
            };
        };

        let already_pending_for_request = ctrl.pending_preflights.borrow().iter().any(|p| {
            p.request_id == request.request_id
                && p.draft_key == request.draft_key
                && p.draft_version == request.draft_version
                && p.host_id == request.host_id
                && p.thread_id == target_thread_id
                && p.last_requested_cursor == Some(before_seq)
        });

        let mut budget = existing_budget.unwrap_or_default();
        if !already_pending_for_request {
            if budget.pages_loaded >= MAX_PREFLIGHT_PAGE_STEPS {
                let terminal = PreflightPaginationTerminal::BudgetExhausted {
                    pages_loaded: budget.pages_loaded,
                };
                ctrl.clear_preflight_tracking(&budget_key);
                return PreflightReviewOutcome::Blocked {
                    reason: terminal.blocked_reason(&missing_item_id),
                };
            }
            if budget.last_requested_cursor == Some(before_seq) {
                let terminal = PreflightPaginationTerminal::CursorStalled {
                    cursor: Some(before_seq),
                };
                ctrl.clear_preflight_tracking(&budget_key);
                return PreflightReviewOutcome::Blocked {
                    reason: terminal.blocked_reason(&missing_item_id),
                };
            }
            budget.pages_loaded = budget.pages_loaded.saturating_add(1);
            budget.last_requested_cursor = Some(before_seq);
            ctrl.record_preflight_budget(budget_key.clone(), budget.clone());
        }

        // Strict `(host_id, thread_id, cursor)` deduplication backed ONLY by live
        // `PageCoordinatorState` in-flight work (`P1-2`, `P2-01`): if no coordinator request is
        // active for `(host_id, thread_id, before_seq)`, prune stale pending entries from other
        // requests so a new request ALWAYS dispatches a fresh page load instead of stalling.
        let already_in_flight = if already_pending_for_request {
            true
        } else {
            is_older_page_already_active_for(
                ui,
                ctrl,
                request.host_id.as_deref(),
                target_thread_id,
                before_seq,
                Some(&budget_key),
            )
        };

        let pending = PendingMessagePreflight {
            request_id: request.request_id,
            draft_key: request.draft_key.clone(),
            draft_version: request.draft_version,
            host_id: request.host_id.clone(),
            shared_workspace_id: remote_shared_ws.clone(),
            thread_id: target_thread_id.to_owned(),
            missing_item_id: missing_item_id.clone(),
            pages_loaded: budget.pages_loaded,
            last_requested_cursor: Some(before_seq),
            last_consumed_outcome: None,
            tracked_in_store_context: ui.preflight_context(request.request_id).is_some(),
        };
        ctrl.record_pending_preflight(pending);

        // P2-01: `210` is the single initiator for message-annotation `NeedPage` pagination;
        // dispatch through `UiIntent::DispatchCore` strictly once per distinct active request.
        if !already_in_flight {
            dispatch_preflight_older_page(
                ui,
                ctrl,
                request.host_id.as_deref(),
                remote_shared_ws.as_deref(),
                target_thread_id,
                before_seq,
            );
            // B02: if synchronous dispatch failed immediately (e.g. Disconnected / missing
            // command transport / read-isolated), `dispatch.rs` synchronously emitted
            // `PageOutcomeKind::Failed`, which already popped `pending` and latched
            // `PageLoadFailed` into `preflight_budgets`. Return `Blocked` right away so `208`
            // never enters a dead `NeedPage` wait!
            let sync_terminal = ctrl
                .preflight_budgets
                .borrow()
                .get(&budget_key)
                .and_then(|b| b.terminal.clone());
            if let Some(terminal) = sync_terminal {
                ctrl.clear_preflight_tracking(&budget_key);
                return PreflightReviewOutcome::Blocked {
                    reason: terminal.blocked_reason(&missing_item_id),
                };
            }
        }

        return PreflightReviewOutcome::NeedPage {
            request_id: request.request_id,
            thread_id: target_thread_id.to_owned(),
            item_id: Some(missing_item_id),
        };
    }

    ctrl.clear_preflight_tracking(&budget_key);
    PreflightReviewOutcome::Ready
}

/// Checks whether one or more resolved raw Markdown slices (single-span or cross-message
/// `extra_ranges`) still match the saved visible `quote` (`P1-3`).
pub fn source_spans_match_quote(span_slices: &[&str], quote: &str) -> bool {
    if span_slices.is_empty() || quote.trim().is_empty() {
        return false;
    }
    if span_slices.len() == 1 {
        return source_slice_matches_quote(span_slices[0], quote);
    }
    let joined_newline = span_slices.join("\n");
    if source_slice_matches_quote(&joined_newline, quote) {
        return true;
    }
    let joined_space = span_slices.join(" ");
    source_slice_matches_quote(&joined_space, quote)
}

/// Checks whether the raw Markdown slice at an annotation's persisted UTF-8 byte range still
/// matches the saved visible `quote` (allowing line-ending normalization, whitespace collapse,
/// and inline Markdown syntax delimiters such as `**bold**` -> `bold`).
pub fn source_slice_matches_quote(raw_slice: &str, quote: &str) -> bool {
    let norm_raw = normalize_line_endings(raw_slice).trim().to_owned();
    let norm_quote = normalize_line_endings(quote).trim().to_owned();
    if norm_raw.is_empty() || norm_quote.is_empty() {
        return false;
    }
    if norm_raw == norm_quote {
        return true;
    }
    let collapsed_raw = collapse_whitespace(&norm_raw);
    let collapsed_quote = collapse_whitespace(&norm_quote);
    if collapsed_raw == collapsed_quote {
        return true;
    }
    let stripped_raw = strip_common_inline_markdown(&collapsed_raw);
    let stripped_quote = strip_common_inline_markdown(&collapsed_quote);
    if !stripped_raw.is_empty() && stripped_raw == stripped_quote {
        return true;
    }
    // N03: decode standard HTML/Markdown entities strictly on the raw Markdown side (matching
    // `nsh_base::text_view::source_map` display projection, e.g. `&amp;` -> `&`) so valid
    // entity selections pass preflight while true edits/corruption remain strictly `StaleLocked`.
    let decoded_raw = collapse_whitespace(&decode_common_html_entities(&stripped_raw));
    !decoded_raw.is_empty() && decoded_raw == stripped_quote
}

/// Decodes standard HTML/Markdown character entities (`&amp;`, `&lt;`, `&gt;`, `&quot;`,
/// `&apos;`, `&nbsp;`, and valid numeric references `&#DEC;` / `&#xHEX;`) on the raw source slice
/// without modifying unknown or malformed sequences (`N03`).
pub fn decode_common_html_entities(s: &str) -> String {
    if !s.contains('&') {
        return s.to_owned();
    }
    let bytes = s.as_bytes();
    let mut out = String::with_capacity(s.len());
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] == b'&' {
            let search_end = (i + 16).min(bytes.len());
            if let Some(rel_semi) = bytes[i + 1..search_end].iter().position(|&b| b == b';') {
                let semi_idx = i + 1 + rel_semi;
                if s.is_char_boundary(i + 1) && s.is_char_boundary(semi_idx) {
                    let entity = &s[i + 1..semi_idx];
                    let decoded = match entity {
                        "amp" => Some('&'),
                        "lt" => Some('<'),
                        "gt" => Some('>'),
                        "quot" => Some('"'),
                        "apos" => Some('\''),
                        "nbsp" => Some(' '),
                        _ => {
                            if let Some(hex) = entity
                                .strip_prefix("#x")
                                .or_else(|| entity.strip_prefix("#X"))
                            {
                                (!hex.is_empty() && hex.bytes().all(|b| b.is_ascii_hexdigit()))
                                    .then(|| u32::from_str_radix(hex, 16).ok())
                                    .flatten()
                                    .filter(|&code| code != 0)
                                    .and_then(char::from_u32)
                            } else if let Some(dec) = entity.strip_prefix('#') {
                                (!dec.is_empty() && dec.bytes().all(|b| b.is_ascii_digit()))
                                    .then(|| dec.parse::<u32>().ok())
                                    .flatten()
                                    .filter(|&code| code != 0)
                                    .and_then(char::from_u32)
                            } else {
                                None
                            }
                        }
                    };
                    if let Some(ch) = decoded {
                        out.push(ch);
                        i = semi_idx + 1;
                        continue;
                    }
                }
            }
        }
        if let Some(ch) = s[i..].chars().next() {
            out.push(ch);
            i += ch.len_utf8();
        } else {
            break;
        }
    }
    out
}

fn normalize_line_endings(s: &str) -> String {
    s.replace("\r\n", "\n").replace('\r', "\n")
}

fn collapse_whitespace(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn unwrap_inline_markdown_links(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = String::with_capacity(s.len());
    let mut i = 0usize;
    while i < bytes.len() {
        let is_img = bytes[i] == b'!' && bytes.get(i + 1) == Some(&b'[');
        let open_bracket = if is_img {
            Some(i + 1)
        } else if bytes[i] == b'[' {
            Some(i)
        } else {
            None
        };
        if let Some(lb) = open_bracket {
            // Find matching `]` followed immediately by `(`.
            let mut depth = 0usize;
            let mut rb_opt = None;
            let mut j = lb + 1;
            while j < bytes.len() {
                match bytes[j] {
                    b'[' => depth += 1,
                    b']' => {
                        if depth == 0 {
                            rb_opt = Some(j);
                            break;
                        }
                        depth -= 1;
                    }
                    _ => {}
                }
                j += 1;
            }
            if let Some(rb) = rb_opt
                && bytes.get(rb + 1) == Some(&b'(')
            {
                let mut pdepth = 0usize;
                let mut rp_opt = None;
                let mut k = rb + 2;
                while k < bytes.len() {
                    match bytes[k] {
                        b'(' => pdepth += 1,
                        b')' => {
                            if pdepth == 0 {
                                rp_opt = Some(k);
                                break;
                            }
                            pdepth -= 1;
                        }
                        _ => {}
                    }
                    k += 1;
                }
                if let Some(rp) = rp_opt
                    && s.is_char_boundary(lb + 1)
                    && s.is_char_boundary(rb)
                {
                    out.push_str(&s[(lb + 1)..rb]);
                    i = rp + 1;
                    continue;
                }
            }
        }
        if let Some(ch) = s[i..].chars().next() {
            out.push(ch);
            i += ch.len_utf8();
        } else {
            break;
        }
    }
    out
}

fn strip_common_inline_markdown(s: &str) -> String {
    unwrap_inline_markdown_links(s)
        .replace("**", "")
        .replace("__", "")
        .replace("~~", "")
        .replace('`', "")
        .replace('*', "")
        .trim()
        .to_owned()
}

fn is_older_page_already_active_for(
    ui: &UiStore,
    ctrl: &MessageExtrasController,
    host_id: Option<&str>,
    thread_id: &str,
    before_seq: i64,
    keep_request: Option<&PreflightBudgetKey>,
) -> bool {
    // B01: query the authoritative `PageCoordinatorState::is_page_active_for` covering BOTH local
    // (including FIFO overflow queues) AND remote (`LoadRemoteTranscriptPage`) in-flight/pending
    // requests so same-cursor concurrent remote preflights never prune active waiters!
    let coord_active = ui.page_coordinator.borrow().is_page_active_for(
        PageConsumer::Transcript,
        host_id,
        thread_id,
        PageDirection::Older,
        before_seq,
    );
    if coord_active {
        return true;
    }
    // P1-2: no live in-flight request exists in `PageCoordinatorState` for this `(thread, cursor)`,
    // so any leftover pending preflight entries targeting it are stale/abandoned -> prune them and
    // allow the new request to genuinely dispatch a fresh older-page load!
    ctrl.pending_preflights.borrow_mut().retain(|p| {
        let is_same_cursor = p.host_id.as_deref() == host_id
            && p.thread_id == thread_id
            && p.last_requested_cursor == Some(before_seq);
        if !is_same_cursor {
            return true;
        }
        keep_request.is_some_and(|k| {
            p.request_id == k.request_id
                && p.draft_key == k.draft_key
                && p.draft_version == k.draft_version
        })
    });
    false
}

/// Authoritative exact-target page error handler driven by `ui.page_outcomes` (`B01` / `B02`).
///
/// Directly fails ONLY `pending_preflights` matching the exact `(host_id, thread_id)` carried by
/// [`crate::contracts::ports::PageOutcomeNotice`], latching `PageLoadFailed` and emitting
/// [`PreflightRevalidateNotice`] for `208` without ever guessing via
/// `last_dispatched_local_older_thread` or touching queued sibling threads.
pub fn notify_preflight_page_error_for_target(
    ui: &UiStore,
    ctrl: &MessageExtrasController,
    host_id: Option<&str>,
    thread_id: &str,
    message: &str,
) -> usize {
    let (drained, has_remaining_for_target) = {
        let mut pending = ctrl.pending_preflights.borrow_mut();
        let mut failed = Vec::new();
        let mut remaining = Vec::with_capacity(pending.len());
        let mut kept_for_target = false;
        for item in pending.drain(..) {
            if item.host_id.as_deref() == host_id && item.thread_id == thread_id {
                // D06: when a newer same-thread request superseded an older pending-dispatch
                // cursor/generation, the parent layer registers the new request FIRST and then
                // emits `PageOutcomeKind::Failed` for the replaced old request. Preserve any
                // waiter whose own requested cursor is STILL active in `PageCoordinatorState`!
                let cursor_still_active = item.last_requested_cursor.is_some_and(|cursor| {
                    super::coord_has_active_transcript_older_cursor(
                        &ui.page_coordinator.borrow(),
                        host_id,
                        thread_id,
                        cursor,
                    )
                });
                if cursor_still_active {
                    kept_for_target = true;
                    remaining.push(item);
                    continue;
                }
                let budget_key = PreflightBudgetKey::from_pending(&item);
                ctrl.record_preflight_budget(
                    budget_key,
                    PreflightPaginationBudget {
                        pages_loaded: item.pages_loaded,
                        last_requested_cursor: item.last_requested_cursor,
                        terminal: Some(PreflightPaginationTerminal::PageLoadFailed {
                            message: message.to_owned(),
                        }),
                    },
                );
                failed.push(item);
            } else {
                remaining.push(item);
            }
        }
        *pending = remaining;
        (failed, kept_for_target)
    };

    if !has_remaining_for_target {
        if let Some(hid) = host_id {
            let clear = ctrl
                .last_dispatched_remote_older_target
                .borrow()
                .as_ref()
                .is_some_and(|(lh, lt)| lh == hid && lt == thread_id);
            if clear {
                *ctrl.last_dispatched_remote_older_target.borrow_mut() = None;
            }
        } else {
            let clear =
                ctrl.last_dispatched_local_older_thread.borrow().as_deref() == Some(thread_id);
            if clear {
                *ctrl.last_dispatched_local_older_thread.borrow_mut() = None;
            }
        }
    }

    let count = drained.len();
    for entry in drained {
        ui.preflight_revalidate.notify(
            ui,
            &PreflightRevalidateNotice {
                request_id: entry.request_id,
                draft_key: entry.draft_key,
                draft_version: entry.draft_version,
                source_slot: PREFLIGHT_SLOT_MESSAGE_ANNOTATIONS,
            },
        );
    }
    count
}

fn parse_error_operation_and_target(operation: &str) -> (&str, Option<&str>) {
    let trimmed = operation.trim();
    if let Some((prefix, rest)) = trimmed.split_once('(')
        && let Some(inner) = rest.strip_suffix(')')
    {
        return (prefix.trim(), Some(inner.trim()));
    }
    (trimmed, None)
}

/// Cleans up affected `pending_preflights` entries when a transcript pagination command fails
/// with `CoreEvent::Error { operation, message }`, latching [`PreflightPaginationTerminal::PageLoadFailed`]
/// for the failed submission and emitting [`PreflightRevalidateNotice`] so `208` exits
/// `AwaitingPage` cleanly while subsequent retry requests are completely unblocked (`P1-2`, `P2-1`).
///
/// Strictly isolates error attribution: an untargeted local `"LoadOlderTranscriptPage"` error
/// (which core emits without a thread suffix) NEVER broadcast-kills all concurrent local threads;
/// it resolves strictly against `last_dispatched_local_older_thread`, then the active local
/// thread, then a sole unique pending local thread.
pub fn notify_preflight_page_error(
    ui: &UiStore,
    ctrl: &MessageExtrasController,
    operation: &str,
    message: &str,
) -> usize {
    let (base_op, target_arg) = parse_error_operation_and_target(operation);
    let is_local_older = matches!(
        base_op,
        "LoadOlderTranscriptPage" | "LoadTranscriptUntilSeq"
    );
    let is_remote_page = base_op == "LoadRemoteTranscriptPage";
    if !is_local_older && !is_remote_page {
        return 0;
    }

    let explicit_target = target_arg.map(str::trim).filter(|s| !s.is_empty());

    // Pre-compute active thread context before borrowing `pending_preflights`.
    let (active_local_tid, active_remote_pair) = {
        let model = ui.model.borrow();
        if let Some(r) = model.active_remote_thread.as_ref() {
            (None, Some((r.host_id.clone(), r.summary.thread_id.clone())))
        } else {
            let local = model
                .active_thread_id
                .clone()
                .or_else(|| model.viewing_archived_thread.as_ref().map(|t| t.id.clone()));
            (local, None)
        }
    };

    let (drained, clear_last_local, clear_last_remote) = {
        let mut pending = ctrl.pending_preflights.borrow_mut();

        let resolved_local_target: Option<String> = if is_local_older {
            if let Some(arg) = explicit_target {
                Some(arg.to_owned())
            } else {
                let last_disp = ctrl.last_dispatched_local_older_thread.borrow().clone();
                if let Some(tid) = last_disp
                    && pending
                        .iter()
                        .any(|p| p.host_id.is_none() && p.thread_id == tid)
                {
                    Some(tid)
                } else if let Some(tid) = active_local_tid
                    && pending
                        .iter()
                        .any(|p| p.host_id.is_none() && p.thread_id == tid)
                {
                    Some(tid)
                } else {
                    let mut unique_tid: Option<&str> = None;
                    let mut multiple = false;
                    for p in pending.iter().filter(|p| p.host_id.is_none()) {
                        match unique_tid {
                            None => unique_tid = Some(p.thread_id.as_str()),
                            Some(prev) if prev != p.thread_id => {
                                multiple = true;
                                break;
                            }
                            _ => {}
                        }
                    }
                    if !multiple {
                        unique_tid.map(str::to_owned)
                    } else {
                        None
                    }
                }
            }
        } else {
            None
        };

        let resolved_remote_target: Option<(Option<String>, Option<String>)> = if is_remote_page {
            if let Some(arg) = explicit_target {
                if let Some((h, t)) = arg.split_once('/') {
                    Some((Some(h.to_owned()), Some(t.to_owned())))
                } else {
                    Some((None, Some(arg.to_owned())))
                }
            } else {
                let last_disp = ctrl.last_dispatched_remote_older_target.borrow().clone();
                if let Some((h, t)) = last_disp
                    && pending
                        .iter()
                        .any(|p| p.host_id.as_deref() == Some(h.as_str()) && p.thread_id == t)
                {
                    Some((Some(h), Some(t)))
                } else if let Some((h, t)) = active_remote_pair
                    && pending
                        .iter()
                        .any(|p| p.host_id.as_deref() == Some(h.as_str()) && p.thread_id == t)
                {
                    Some((Some(h), Some(t)))
                } else {
                    let mut unique_pair: Option<(&str, &str)> = None;
                    let mut multiple = false;
                    for p in pending.iter() {
                        let Some(h) = p.host_id.as_deref() else {
                            continue;
                        };
                        let pair = (h, p.thread_id.as_str());
                        match unique_pair {
                            None => unique_pair = Some(pair),
                            Some(prev) if prev != pair => {
                                multiple = true;
                                break;
                            }
                            _ => {}
                        }
                    }
                    if !multiple {
                        unique_pair.map(|(h, t)| (Some(h.to_owned()), Some(t.to_owned())))
                    } else {
                        None
                    }
                }
            }
        } else {
            None
        };

        let mut failed = Vec::new();
        let mut remaining = Vec::with_capacity(pending.len());

        for item in pending.drain(..) {
            let matches = if is_local_older {
                item.host_id.is_none()
                    && resolved_local_target
                        .as_deref()
                        .is_some_and(|tid| item.thread_id == tid)
            } else {
                item.host_id.is_some()
                    && match resolved_remote_target.as_ref() {
                        Some((Some(h), Some(t))) => {
                            item.host_id.as_deref() == Some(h.as_str()) && item.thread_id == *t
                        }
                        Some((None, Some(arg))) => {
                            item.thread_id == *arg || item.host_id.as_deref() == Some(arg.as_str())
                        }
                        _ => false,
                    }
            };
            if matches {
                // E03 + F07: if parent `PageCoordinatorState` STILL holds an active,
                // pending-dispatch, or queued `Transcript` older-page request for this waiter's
                // cursor/target, the parent reducer deliberately isolated this raw
                // `CoreEvent::Error` (or issued a disambiguation confirmation read) and did NOT
                // terminate the current request -> preserve the waiter and emit zero errors!
                let still_active_in_coord = {
                    let coord = ui.page_coordinator.borrow();
                    let item_host = item.host_id.as_deref();
                    item.last_requested_cursor.is_some_and(|cursor| {
                        super::coord_has_active_transcript_older_cursor(
                            &coord,
                            item_host,
                            &item.thread_id,
                            cursor,
                        )
                    }) || super::coord_has_active_transcript_older(
                        &coord,
                        item_host,
                        &item.thread_id,
                    )
                };
                if still_active_in_coord {
                    remaining.push(item);
                    continue;
                }
                let budget_key = PreflightBudgetKey::from_pending(&item);
                ctrl.record_preflight_budget(
                    budget_key,
                    PreflightPaginationBudget {
                        pages_loaded: item.pages_loaded,
                        last_requested_cursor: item.last_requested_cursor,
                        terminal: Some(PreflightPaginationTerminal::PageLoadFailed {
                            message: message.to_owned(),
                        }),
                    },
                );
                failed.push(item);
            } else {
                remaining.push(item);
            }
        }
        *pending = remaining;
        (failed, resolved_local_target, resolved_remote_target)
    };

    let should_clear_local = !drained.is_empty()
        && clear_last_local.as_deref().is_some_and(|tid| {
            ctrl.last_dispatched_local_older_thread.borrow().as_deref() == Some(tid)
                && !super::coord_has_active_transcript_older(
                    &ui.page_coordinator.borrow(),
                    None,
                    tid,
                )
        });
    if should_clear_local {
        *ctrl.last_dispatched_local_older_thread.borrow_mut() = None;
    }
    let should_clear_remote = !drained.is_empty()
        && match clear_last_remote.as_ref() {
            Some((Some(h), Some(t))) => {
                ctrl.last_dispatched_remote_older_target
                    .borrow()
                    .as_ref()
                    .is_some_and(|(lh, lt)| lh == h && lt == t)
                    && !super::coord_has_active_transcript_older(
                        &ui.page_coordinator.borrow(),
                        Some(h.as_str()),
                        t,
                    )
            }
            _ => false,
        };
    if should_clear_remote {
        *ctrl.last_dispatched_remote_older_target.borrow_mut() = None;
    }

    let count = drained.len();
    for entry in drained {
        ui.preflight_revalidate.notify(
            ui,
            &PreflightRevalidateNotice {
                request_id: entry.request_id,
                draft_key: entry.draft_key,
                draft_version: entry.draft_version,
                source_slot: PREFLIGHT_SLOT_MESSAGE_ANNOTATIONS,
            },
        );
    }
    count
}

fn dispatch_preflight_older_page(
    ui: &UiStore,
    ctrl: &MessageExtrasController,
    host_id: Option<&str>,
    remote_shared_workspace_id: Option<&str>,
    thread_id: &str,
    before_seq: i64,
) {
    if let Some(hid) = host_id {
        *ctrl.last_dispatched_remote_older_target.borrow_mut() =
            Some((hid.to_owned(), thread_id.to_owned()));
    } else {
        *ctrl.last_dispatched_local_older_thread.borrow_mut() = Some(thread_id.to_owned());
    }
    let cmd = if let Some(hid) = host_id {
        UiCommand::LoadRemoteTranscriptPage {
            host_id: hid.to_owned(),
            thread_id: thread_id.to_owned(),
            shared_workspace_id: remote_shared_workspace_id.map(str::to_owned),
            before_seq: Some(before_seq),
            after_seq: None,
            limit: DEFAULT_TRANSCRIPT_PAGE_SIZE,
        }
    } else {
        UiCommand::LoadOlderTranscriptPage {
            thread_id: thread_id.to_owned(),
            before_seq,
            limit: DEFAULT_TRANSCRIPT_PAGE_SIZE,
        }
    };
    ctrl.dispatch_intent(ui, UiIntent::DispatchCore(Box::new(cmd)));
}

/// Inserts or updates a bounded per-submission preflight pagination budget entry (`P2-01`).
pub(crate) fn upsert_bounded_preflight_budget(
    map: &mut std::collections::HashMap<PreflightBudgetKey, PreflightPaginationBudget>,
    key: PreflightBudgetKey,
    budget: PreflightPaginationBudget,
) {
    if !map.contains_key(&key)
        && map.len() >= MAX_TRACKED_PREFLIGHT_BUDGETS
        && let Some(oldest) = map.keys().min_by_key(|k| k.request_id).cloned()
    {
        map.remove(&oldest);
    }
    map.insert(key, budget);
}

/// Called from `210`'s `CoreEvent` observer whenever a transcript page or thread refresh arrives
/// for `(host_id, thread_id)` (`P1-2`, `P2-1`).
///
/// - [`PreflightPageEventKind::OlderPageReply`]: full continuation pass (notifies `208` if the
///   target became resident or hit `NoMoreHistory` / `BudgetExhausted` / `CursorStalled`, or
///   dispatches the next older page if `earliest_loaded_seq` strictly advanced).
/// - [`PreflightPageEventKind::PassiveRefresh`]: strictly read-only residency check; notifies
///   `208` ONLY if the target item naturally became resident and NEVER advances budgets or latches
///   `CursorStalled` / `Blocked`.
/// - [`PreflightPageEventKind::ThreadClosed`]: clears pending entries for the closed thread and
///   notifies `208` so revalidation transitions cleanly to `Blocked` without `CursorStalled`.
pub fn notify_preflight_page_loaded(
    ui: &UiStore,
    ctrl: &MessageExtrasController,
    host_id: Option<&str>,
    thread_id: &str,
    event_kind: PreflightPageEventKind,
) -> usize {
    notify_preflight_page_loaded_with_outcome(ui, ctrl, host_id, thread_id, event_kind, None)
}

/// Authoritative variant of [`notify_preflight_page_loaded`] carrying the `(generation, cursor_seq)`
/// token from [`crate::contracts::ports::PageOutcomeNotice`] to guarantee per-page deduplication
/// (`B01`).
pub fn notify_preflight_page_loaded_with_outcome(
    ui: &UiStore,
    ctrl: &MessageExtrasController,
    host_id: Option<&str>,
    thread_id: &str,
    event_kind: PreflightPageEventKind,
    outcome_token: Option<(u64, i64)>,
) -> usize {
    struct NextPageContinuation {
        host_id: Option<String>,
        shared_workspace_id: Option<String>,
        thread_id: String,
        before_seq: i64,
    }

    let (ready_to_notify, continuations) = {
        let mut pending = ctrl.pending_preflights.borrow_mut();
        let mut drained = Vec::new();
        let mut remaining = Vec::with_capacity(pending.len());
        let mut to_continue: Vec<NextPageContinuation> = Vec::new();

        let model = ui.model.borrow();
        let (thread, remote_sws) = match host_id {
            Some(hid) => model
                .active_remote_thread
                .as_ref()
                .filter(|r| r.host_id == hid && r.summary.thread_id == thread_id)
                .map(|r| (Some(&r.thread), Some(r.shared_workspace_id.clone())))
                .unwrap_or((None, None)),
            None => (
                model
                    .threads
                    .iter()
                    .find(|t| t.id == thread_id)
                    .or_else(|| {
                        model
                            .viewing_archived_thread
                            .as_ref()
                            .filter(|t| t.id == thread_id)
                    }),
                None,
            ),
        };

        for mut item in pending.drain(..) {
            let matches_thread = item.host_id.as_deref() == host_id && item.thread_id == thread_id;
            if !matches_thread {
                remaining.push(item);
                continue;
            }
            let budget_key = PreflightBudgetKey::from_pending(&item);
            // N01: if this request was registered in `UiStore::preflight_context` and has since
            // been removed/cancelled by `208` or evicted, drop it cleanly without continuing!
            if item.tracked_in_store_context && ui.preflight_context(item.request_id).is_none() {
                ctrl.preflight_budgets.borrow_mut().remove(&budget_key);
                continue;
            }
            // E03: if this is an unauthenticated raw `CoreEvent` observer fallback
            // (`outcome_token.is_none()`) while parent `PageCoordinatorState` STILL holds an
            // active, pending-dispatch, or queued request for this waiter's cursor/target, the
            // parent reducer deliberately isolated this late reply and did NOT claim it as the
            // landing response for the active request. Downgrade strictly to a read-only residency
            // check so we NEVER decrement pagination budget or falsely latch `CursorStalled`!
            let effective_kind = if event_kind == PreflightPageEventKind::OlderPageReply
                && outcome_token.is_none()
            {
                let coord_still_active = {
                    let coord = ui.page_coordinator.borrow();
                    item.last_requested_cursor.is_some_and(|cursor| {
                        super::coord_has_active_transcript_older_cursor(
                            &coord, host_id, thread_id, cursor,
                        )
                    }) || (item.last_requested_cursor.is_none()
                        && super::coord_has_active_transcript_older(&coord, host_id, thread_id))
                };
                if coord_still_active {
                    PreflightPageEventKind::PassiveRefresh
                } else {
                    event_kind
                }
            } else {
                event_kind
            };
            // B01: deduplicate identical `(generation, cursor_seq)` outcome replay.
            if effective_kind == PreflightPageEventKind::OlderPageReply
                && let Some(token) = outcome_token
            {
                if item.last_consumed_outcome == Some(token) {
                    remaining.push(item);
                    continue;
                }
                item.last_consumed_outcome = Some(token);
            }
            match effective_kind {
                PreflightPageEventKind::ThreadClosed => {
                    ctrl.preflight_budgets.borrow_mut().remove(&budget_key);
                    drained.push(item);
                    continue;
                }
                PreflightPageEventKind::PassiveRefresh => {
                    let found = thread.is_some_and(|t| {
                        t.transcript
                            .iter()
                            .any(|it| it.id() == item.missing_item_id)
                    });
                    if found {
                        drained.push(item);
                    } else {
                        remaining.push(item);
                    }
                    continue;
                }
                PreflightPageEventKind::OlderPageReply => {}
            }
            match thread {
                None => {
                    ctrl.record_preflight_budget(
                        budget_key,
                        PreflightPaginationBudget {
                            pages_loaded: item.pages_loaded,
                            last_requested_cursor: item.last_requested_cursor,
                            terminal: Some(PreflightPaginationTerminal::NoMoreHistory),
                        },
                    );
                    drained.push(item);
                }
                Some(t) => {
                    let found = t
                        .transcript
                        .iter()
                        .any(|it| it.id() == item.missing_item_id);
                    if found {
                        drained.push(item);
                        continue;
                    }
                    if !t.has_more_history() {
                        ctrl.record_preflight_budget(
                            budget_key,
                            PreflightPaginationBudget {
                                pages_loaded: item.pages_loaded,
                                last_requested_cursor: item.last_requested_cursor,
                                terminal: Some(PreflightPaginationTerminal::NoMoreHistory),
                            },
                        );
                        drained.push(item);
                        continue;
                    }
                    if item.pages_loaded >= MAX_PREFLIGHT_PAGE_STEPS {
                        ctrl.record_preflight_budget(
                            budget_key,
                            PreflightPaginationBudget {
                                pages_loaded: item.pages_loaded,
                                last_requested_cursor: item.last_requested_cursor,
                                terminal: Some(PreflightPaginationTerminal::BudgetExhausted {
                                    pages_loaded: item.pages_loaded,
                                }),
                            },
                        );
                        drained.push(item);
                        continue;
                    }
                    // P1-2 / P2-01: continue automatically to the next older page ONLY when
                    // `earliest_loaded_seq` strictly advances; otherwise latch `CursorStalled`
                    // so revalidation immediately transitions to `Blocked` terminal state.
                    if let Some(next_cursor) = t.earliest_loaded_seq
                        && item
                            .last_requested_cursor
                            .is_none_or(|prev| next_cursor < prev)
                    {
                        item.pages_loaded = item.pages_loaded.saturating_add(1);
                        item.last_requested_cursor = Some(next_cursor);
                        ctrl.record_preflight_budget(
                            budget_key,
                            PreflightPaginationBudget {
                                pages_loaded: item.pages_loaded,
                                last_requested_cursor: Some(next_cursor),
                                terminal: None,
                            },
                        );
                        let sws = item
                            .shared_workspace_id
                            .clone()
                            .or_else(|| remote_sws.clone());
                        let already_queued = to_continue.iter().any(|c| {
                            c.host_id == item.host_id
                                && c.thread_id == item.thread_id
                                && c.before_seq == next_cursor
                        });
                        if !already_queued {
                            to_continue.push(NextPageContinuation {
                                host_id: item.host_id.clone(),
                                shared_workspace_id: sws,
                                thread_id: item.thread_id.clone(),
                                before_seq: next_cursor,
                            });
                        }
                        remaining.push(item);
                    } else {
                        // Stalled or missing cursor: latch terminal `CursorStalled` and notify
                        // `208` immediately so it exits `AwaitingPage` into `Blocked`.
                        ctrl.record_preflight_budget(
                            budget_key,
                            PreflightPaginationBudget {
                                pages_loaded: item.pages_loaded,
                                last_requested_cursor: item.last_requested_cursor,
                                terminal: Some(PreflightPaginationTerminal::CursorStalled {
                                    cursor: t.earliest_loaded_seq,
                                }),
                            },
                        );
                        drained.push(item);
                    }
                }
            }
        }
        *pending = remaining;
        (drained, to_continue)
    };

    if event_kind == PreflightPageEventKind::OlderPageReply
        && (outcome_token.is_some()
            || !super::coord_has_active_transcript_older(
                &ui.page_coordinator.borrow(),
                host_id,
                thread_id,
            ))
    {
        if let Some(hid) = host_id {
            let matches_last = ctrl
                .last_dispatched_remote_older_target
                .borrow()
                .as_ref()
                .is_some_and(|(h, t)| h == hid && t == thread_id);
            if matches_last {
                *ctrl.last_dispatched_remote_older_target.borrow_mut() = None;
            }
        } else {
            let matches_last =
                ctrl.last_dispatched_local_older_thread.borrow().as_deref() == Some(thread_id);
            if matches_last {
                *ctrl.last_dispatched_local_older_thread.borrow_mut() = None;
            }
        }
    }

    for cont in continuations {
        // Avoid duplicate dispatch if `PageCoordinatorState` already has this exact cursor active
        // (covers local queued/overflow AND remote in-flight/pending pages, `B01`).
        let coord_active = ui.page_coordinator.borrow().is_page_active_for(
            PageConsumer::Transcript,
            cont.host_id.as_deref(),
            &cont.thread_id,
            PageDirection::Older,
            cont.before_seq,
        );
        if !coord_active {
            dispatch_preflight_older_page(
                ui,
                ctrl,
                cont.host_id.as_deref(),
                cont.shared_workspace_id.as_deref(),
                &cont.thread_id,
                cont.before_seq,
            );
        }
    }

    let count = ready_to_notify.len();
    for entry in ready_to_notify {
        ui.preflight_revalidate.notify(
            ui,
            &PreflightRevalidateNotice {
                request_id: entry.request_id,
                draft_key: entry.draft_key,
                draft_version: entry.draft_version,
                source_slot: PREFLIGHT_SLOT_MESSAGE_ANNOTATIONS,
            },
        );
    }
    count
}
