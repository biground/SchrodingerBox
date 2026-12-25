//! Independent message-annotation preflight review slot (`PREFLIGHT_SLOT_MESSAGE_ANNOTATIONS`,
//! `WO-210`, `WO-200 §2.2`, `DISPATCH.md §4`).
//!
//! Strictly coexists with `211`'s sibling Diff annotation preflight slot inside
//! [`crate::contracts::CompositePreflightReviewPort`] without overwriting any sibling slot:
//! - Missing message page (`thread.has_more_history()`) -> triggers bounded older page load and
//!   returns `PreflightReviewOutcome::NeedPage`, recording a pending continuation entry; once the
//!   loaded page arrives, emits [`PreflightRevalidateNotice`] (`source_slot = PREFLIGHT_SLOT_MESSAGE_ANNOTATIONS`)
//!   so `208` revalidates its immutable send snapshot once.
//! - Source text mismatch / shifted UTF-8 boundaries -> returns `PreflightReviewOutcome::StaleLocked`
//!   carrying every mismatched `stale_annotation_ids`.
//! - Corrupted anchor (`source_start >= source_end`, empty target, streaming target, missing/wrong
//!   thread owner, or permanently missing item when no older history exists) -> fail-closed
//!   `PreflightReviewOutcome::Blocked`.

use std::rc::Rc;

use workbench_core::command::UiCommand;
use workbench_core::model::{
    DEFAULT_TRANSCRIPT_PAGE_SIZE, DraftAnnotation, ThreadSummary, TranscriptItem,
    parse_file_preview_annotation_target,
};

use crate::bridge::dispatch::dispatch_core_command;
use crate::contracts::{
    PREFLIGHT_SLOT_MESSAGE_ANNOTATIONS, PreflightRevalidateNotice, PreflightReviewOutcome,
    PreflightReviewPort, PreflightReviewRequest, is_diff_annotation,
};
use crate::store::UiStore;

use super::MessageExtrasController;

/// Target item ID used by `/btw` side-explanation conclusion citations (`212`).
pub const BTW_CONCLUSION_TARGET_ID: &str = "workbench-btw-conclusion";

/// Pending `NeedPage` continuation tracked by `210` so `OlderTranscriptPageLoaded` /
/// `RemoteThreadResynced` emits [`PreflightRevalidateNotice`] back to `208`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PendingMessagePreflight {
    pub request_id: u64,
    pub draft_key: String,
    pub draft_version: u64,
    pub host_id: Option<String>,
    pub thread_id: String,
    pub missing_item_id: String,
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
        for (span_idx, (span_tid, span_range)) in ann.all_spans().enumerate() {
            let Some(target_item) = thread.transcript.iter().find(|it| it.id() == span_tid) else {
                if thread.has_more_history() {
                    if missing_item_for_page.is_none() {
                        missing_item_for_page = Some(span_tid.to_owned());
                    }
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
                if !stale_ids.contains(&ann.id) {
                    stale_ids.push(ann.id.clone());
                }
                continue;
            }

            // Primary span validates against `ann.quote`; continuation spans validate bounds +
            // non-empty UTF-8 slice (since `ann.quote` spans primary + extra joined).
            let raw_slice = &raw_content[span_range];
            if span_idx == 0 && ann.extra_ranges.is_empty() {
                if !source_slice_matches_quote(raw_slice, &ann.quote)
                    && !stale_ids.contains(&ann.id)
                {
                    stale_ids.push(ann.id.clone());
                }
            } else if raw_slice.trim().is_empty() && !stale_ids.contains(&ann.id) {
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
        let pending = PendingMessagePreflight {
            request_id: request.request_id,
            draft_key: request.draft_key.clone(),
            draft_version: request.draft_version,
            host_id: request.host_id.clone(),
            thread_id: target_thread_id.to_owned(),
            missing_item_id: missing_item_id.clone(),
        };
        ctrl.record_pending_preflight(pending);
        trigger_older_page_load_for_preflight(
            ui,
            &thread,
            request.host_id.as_deref(),
            remote_shared_ws.as_deref(),
        );
        return PreflightReviewOutcome::NeedPage {
            request_id: request.request_id,
            thread_id: target_thread_id.to_owned(),
            item_id: Some(missing_item_id),
        };
    }

    PreflightReviewOutcome::Ready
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

fn trigger_older_page_load_for_preflight(
    ui: &UiStore,
    thread: &ThreadSummary,
    host_id: Option<&str>,
    remote_shared_workspace_id: Option<&str>,
) {
    let Some(before_seq) = thread.earliest_loaded_seq else {
        return;
    };
    if let Some(hid) = host_id {
        let _ = dispatch_core_command(
            ui,
            UiCommand::LoadRemoteTranscriptPage {
                host_id: hid.to_owned(),
                thread_id: thread.id.clone(),
                shared_workspace_id: remote_shared_workspace_id.map(str::to_owned),
                before_seq: Some(before_seq),
                after_seq: None,
                limit: DEFAULT_TRANSCRIPT_PAGE_SIZE,
            },
        );
    } else {
        let _ = dispatch_core_command(
            ui,
            UiCommand::LoadOlderTranscriptPage {
                thread_id: thread.id.clone(),
                before_seq,
                limit: DEFAULT_TRANSCRIPT_PAGE_SIZE,
            },
        );
    }
}

/// Called from `210`'s `CoreEvent` observer whenever a transcript page loads for
/// `(host_id, thread_id)`. Emits [`PreflightRevalidateNotice`] to `208` for every matching
/// pending `NeedPage` request whose missing item is now resident (or whose history is exhausted,
/// allowing `208` to finalize a fail-closed decision).
pub fn notify_preflight_page_loaded(
    ui: &UiStore,
    ctrl: &MessageExtrasController,
    host_id: Option<&str>,
    thread_id: &str,
) -> usize {
    let ready_to_notify: Vec<PendingMessagePreflight> = {
        let mut pending = ctrl.pending_preflights.borrow_mut();
        let mut drained = Vec::new();
        let mut remaining = Vec::with_capacity(pending.len());
        let model = ui.model.borrow();
        let thread = match host_id {
            Some(hid) => model
                .active_remote_thread
                .as_ref()
                .filter(|r| r.host_id == hid && r.summary.thread_id == thread_id)
                .map(|r| &r.thread),
            None => model.threads.iter().find(|t| t.id == thread_id),
        };
        for item in pending.drain(..) {
            let matches_thread = item.host_id.as_deref() == host_id && item.thread_id == thread_id;
            if !matches_thread {
                remaining.push(item);
                continue;
            }
            let resolved_or_exhausted = match thread {
                Some(t) => {
                    t.transcript
                        .iter()
                        .any(|it| it.id() == item.missing_item_id)
                        || !t.has_more_history()
                }
                None => true,
            };
            if resolved_or_exhausted {
                drained.push(item);
            } else {
                // Still missing and more history remains: trigger next page step and keep pending.
                remaining.push(item);
            }
        }
        *pending = remaining;
        drained
    };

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
