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
use workbench_core::model::{
    DEFAULT_TRANSCRIPT_PAGE_SIZE, DraftAnnotation, TranscriptItem,
    parse_file_preview_annotation_target,
};

use crate::contracts::{
    PREFLIGHT_SLOT_MESSAGE_ANNOTATIONS, PreflightRevalidateNotice, PreflightReviewOutcome,
    PreflightReviewPort, PreflightReviewRequest, UiIntent, is_diff_annotation,
};
use crate::store::UiStore;

use super::MessageExtrasController;

/// Target item ID used by `/btw` side-explanation conclusion citations (`212`).
pub const BTW_CONCLUSION_TARGET_ID: &str = "workbench-btw-conclusion";

/// Hard upper bound on automatic older-page continuation steps per preflight `NeedPage` request
/// to guarantee bounded termination and zero infinite loops (`P1-2`).
pub const MAX_PREFLIGHT_PAGE_STEPS: u16 = 32;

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
        // File preview and /btw conclusion annotations are validated separately from transcript rows.
        if parse_file_preview_annotation_target(&ann.target_item_id).is_some()
            || ann.target_item_id == BTW_CONCLUSION_TARGET_ID
        {
            continue;
        }
        transcript_anns.push(*ann);
    }

    if transcript_anns.is_empty() {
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
        let pending = PendingMessagePreflight {
            request_id: request.request_id,
            draft_key: request.draft_key.clone(),
            draft_version: request.draft_version,
            host_id: request.host_id.clone(),
            shared_workspace_id: remote_shared_ws.clone(),
            thread_id: target_thread_id.to_owned(),
            missing_item_id: missing_item_id.clone(),
            pages_loaded: u16::from(cursor.is_some()),
            last_requested_cursor: cursor,
        };
        ctrl.record_pending_preflight(pending);

        // P2-1: dispatch bounded older page load through `UiIntent::DispatchCore` so local
        // requests strictly pass through `PageCoordinatorState` (deduplicated against in-flight
        // or queued requests at the same cursor).
        if let Some(before_seq) = cursor {
            dispatch_preflight_older_page(
                ui,
                ctrl,
                request.host_id.as_deref(),
                remote_shared_ws.as_deref(),
                target_thread_id,
                before_seq,
            );
        }

        return PreflightReviewOutcome::NeedPage {
            request_id: request.request_id,
            thread_id: target_thread_id.to_owned(),
            item_id: Some(missing_item_id),
        };
    }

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
    !stripped_raw.is_empty() && stripped_raw == stripped_quote
}

fn normalize_line_endings(s: &str) -> String {
    s.replace("\r\n", "\n").replace('\r', "\n")
}

fn collapse_whitespace(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn strip_common_inline_markdown(s: &str) -> String {
    s.replace("**", "")
        .replace("__", "")
        .replace("~~", "")
        .replace('`', "")
        .replace('*', "")
        .trim()
        .to_owned()
}

fn is_older_page_already_active_for(
    ui: &UiStore,
    host_id: Option<&str>,
    thread_id: &str,
    before_seq: i64,
) -> bool {
    let coord = ui.page_coordinator.borrow();
    let matches = |req: &crate::store::ActivePageRequest| {
        req.host_id.as_deref() == host_id
            && req.thread_id == thread_id
            && req.cursor_seq == before_seq
    };
    coord.older_in_flight.as_ref().is_some_and(matches)
        || coord.older_pending_dispatch.as_ref().is_some_and(matches)
        || coord.queued_older_transcript.as_ref().is_some_and(matches)
}

fn dispatch_preflight_older_page(
    ui: &UiStore,
    ctrl: &MessageExtrasController,
    host_id: Option<&str>,
    remote_shared_workspace_id: Option<&str>,
    thread_id: &str,
    before_seq: i64,
) {
    if is_older_page_already_active_for(ui, host_id, thread_id, before_seq) {
        return;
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

/// Called from `210`'s `CoreEvent` observer whenever a transcript page loads for
/// `(host_id, thread_id)`.
///
/// - If a pending `NeedPage` target item is now resident (or history is exhausted, or the bounded
///   [`MAX_PREFLIGHT_PAGE_STEPS`] cap is reached, or no advancing cursor exists): emits
///   [`PreflightRevalidateNotice`] to `208`.
/// - If the target item is still missing and earlier history remains with a strictly advancing
///   `earliest_loaded_seq`: automatically dispatches the next older page load through
///   `UiIntent::DispatchCore` (`PageCoordinatorState`) and keeps the entry pending (`P1-2`).
pub fn notify_preflight_page_loaded(
    ui: &UiStore,
    ctrl: &MessageExtrasController,
    host_id: Option<&str>,
    thread_id: &str,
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
            match thread {
                None => {
                    drained.push(item);
                }
                Some(t) => {
                    let found = t
                        .transcript
                        .iter()
                        .any(|it| it.id() == item.missing_item_id);
                    if found
                        || !t.has_more_history()
                        || item.pages_loaded >= MAX_PREFLIGHT_PAGE_STEPS
                    {
                        drained.push(item);
                        continue;
                    }
                    // P1-2: continue automatically to the next older page if cursor advanced.
                    if let Some(next_cursor) = t.earliest_loaded_seq
                        && item.last_requested_cursor != Some(next_cursor)
                    {
                        item.pages_loaded = item.pages_loaded.saturating_add(1);
                        item.last_requested_cursor = Some(next_cursor);
                        let sws = item
                            .shared_workspace_id
                            .clone()
                            .or_else(|| remote_sws.clone());
                        to_continue.push(NextPageContinuation {
                            host_id: item.host_id.clone(),
                            shared_workspace_id: sws,
                            thread_id: item.thread_id.clone(),
                            before_seq: next_cursor,
                        });
                        remaining.push(item);
                    } else {
                        // No advancing cursor (e.g. memory-only archived pages or stalled cursor):
                        // notify `208` immediately so it never hangs forever in `AwaitingPage`.
                        drained.push(item);
                    }
                }
            }
        }
        *pending = remaining;
        (drained, to_continue)
    };

    for cont in continuations {
        dispatch_preflight_older_page(
            ui,
            ctrl,
            cont.host_id.as_deref(),
            cont.shared_workspace_id.as_deref(),
            &cont.thread_id,
            cont.before_seq,
        );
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
