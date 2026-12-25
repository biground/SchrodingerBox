//! Two-stage isolated `/btw` sidebar explain domain (`WO-212`, 1:1 parity with `WO-120B`):
//! - **Stage 1 (`BtwPanelMode::Queue`)**: Collect excerpts from the main transcript with zero
//!   network requests, attach optional per-excerpt follow-up questions, pick target engine
//!   (`Codex` / `Pi` / `agy`), enter an optional unified question, and explicitly start an
//!   isolated read-only side explanation.
//! - **Stage 2 (`BtwPanelMode::Session`)**: Isolated read-only side conversation initialized
//!   from a frozen tail snapshot of the originating thread. Strictly validates every incoming
//!   `CoreEvent::BtwExplainDelta` / `CoreEvent::BtwExplainFinished` against BOTH `request_id`
//!   AND originating session `(host_id, thread_id)` so stale or cross-session replies never
//!   contaminate the active panel.
//! - **Origin-preserving citation back into the main composer**: freezes the originating
//!   [`DraftTarget`] when a side-explain session begins so citing or inserting conclusions back
//!   into the main composer ALWAYS emits `UiIntent::MutateDraft` targeting the originating
//!   session—never overwriting an unrelated thread the user switched to later.
//! - **Typography invariant**: all UI text, badges, titles, inputs, and buttons stay `>= px(15.)`.

use std::collections::BTreeMap;
use std::ops::Range;
use std::rc::Rc;

use nsh_core::element::input;
use nsh_core::prelude::*;
use workbench_core::command::{
    BtwPromptExcerpt, BtwPromptHistoryTurn, CoreEvent, UiCommand, build_btw_explain_prompt,
};
use workbench_core::model::{
    AnnotationSourceSpan, DraftAnnotation, HarnessKind, ThreadSummary, TranscriptItem,
    WorkbenchStore, parse_file_preview_annotation_target,
};
use workbench_core::theme::SignalPriority;

use crate::contracts::ports::SYNTHETIC_QUOTE_BTW_CONCLUSION;
use crate::contracts::{DraftMutation, DraftTarget, FeatureCtx, UiIntent};
use crate::store::UiStore;
use crate::theme::{NshTheme, TOAST_DEFAULT_DURATION, ToastTone, current_theme};

/// Synthetic `DraftAnnotation::target_item_id` marking a pure quote reference cited from a `/btw`
/// side-explain conclusion back into the main composer quote slot (`WO-120B`, `P1-02`).
pub const BTW_CONCLUSION_TARGET_ID: &str = SYNTHETIC_QUOTE_BTW_CONCLUSION;

/// Synthetic thread key used when collecting `/btw` items in local empty new-thread state.
pub const BTW_LOCAL_DRAFT_KEY: &str = "__draft__";

/// Hard minimum UI font size floor (`>= 15px`) enforced across all `/btw` UI controls.
pub const BTW_MIN_UI_FONT_PX: f32 = 15.0;

/// Maximum bytes kept for one transcript message inside the frozen `/btw` context snapshot.
const MAX_SNAPSHOT_ITEM_BYTES: usize = 560;
/// Maximum total UTF-8 bytes kept for the frozen `/btw` main-thread tail snapshot.
const MAX_SNAPSHOT_TOTAL_BYTES: usize = 4096;
/// Maximum recent transcript entries scanned when freezing the main-thread tail snapshot.
const MAX_SNAPSHOT_TAIL_ITEMS: usize = 8;

/// Canonical ownership scope identifying which main session owns a `/btw` queue or side session.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BtwOwnerScope {
    /// `None` for local threads / local new-thread draft; `Some(host_id)` for remote threads.
    pub host_id: Option<String>,
    /// Thread ID (or [`BTW_LOCAL_DRAFT_KEY`] for local blank new-thread draft, or
    /// `remote_new::<host>::<sw>` for remote blank new-thread draft).
    pub thread_id: String,
    /// Explicit composer [`DraftTarget`] frozen for safe citation back to the originating session.
    pub draft_target: DraftTarget,
    /// Human-readable session label displayed when the user has switched away to another thread.
    pub display_label: String,
}

impl BtwOwnerScope {
    /// Builds a scope for an existing local thread.
    pub fn local_thread(thread_id: impl Into<String>, label: impl Into<String>) -> Self {
        let tid = thread_id.into();
        let display_label = label.into();
        Self {
            host_id: None,
            draft_target: DraftTarget::Thread(tid.clone()),
            thread_id: tid,
            display_label,
        }
    }

    /// Builds a scope for the local blank new-thread composer state.
    pub fn local_new_thread() -> Self {
        Self {
            host_id: None,
            thread_id: BTW_LOCAL_DRAFT_KEY.to_owned(),
            draft_target: DraftTarget::LocalNewThread,
            display_label: "新会话".to_owned(),
        }
    }

    /// Builds a scope for an existing remote thread on `host_id`.
    pub fn remote_thread(
        host_id: impl Into<String>,
        thread_id: impl Into<String>,
        label: impl Into<String>,
    ) -> Self {
        let host = host_id.into();
        let tid = thread_id.into();
        let draft_key = WorkbenchStore::remote_draft_key(&host, &tid);
        Self {
            host_id: Some(host),
            thread_id: tid,
            draft_target: DraftTarget::Thread(draft_key),
            display_label: label.into(),
        }
    }

    /// Builds a scope for a remote blank new-thread draft on `(host_id, shared_workspace_id)`.
    pub fn remote_new_thread(
        host_id: impl Into<String>,
        shared_workspace_id: impl Into<String>,
    ) -> Self {
        let host = host_id.into();
        let sw = shared_workspace_id.into();
        let draft_key = WorkbenchStore::remote_new_thread_draft_key(&host, &sw);
        Self {
            host_id: Some(host.clone()),
            thread_id: draft_key.clone(),
            draft_target: DraftTarget::Thread(draft_key),
            display_label: format!("远端新会话 ({host})"),
        }
    }

    /// Stable composite storage key isolating local threads and identically-named remote threads.
    pub fn storage_key(&self) -> String {
        match self.host_id.as_deref() {
            Some(host) => format!("remote::{host}::{}", self.thread_id),
            None => format!("local::{}", self.thread_id),
        }
    }

    /// Resolves the active session's [`BtwOwnerScope`] from `WorkbenchStore`.
    pub fn from_store(model: &WorkbenchStore) -> Self {
        if let Some(ref remote) = model.active_remote_thread {
            let title = if remote.summary.title.trim().is_empty() {
                format!("远端 {}", remote.summary.thread_id)
            } else {
                remote.summary.title.clone()
            };
            Self::remote_thread(
                remote.host_id.clone(),
                remote.summary.thread_id.clone(),
                title,
            )
        } else if let Some(ref draft) = model.remote_new_thread_draft {
            Self::remote_new_thread(draft.host_id.clone(), draft.shared_workspace_id.clone())
        } else if let Some(ref tid) = model.active_thread_id {
            let title = model
                .active_display_thread()
                .map(|t| t.title.clone())
                .filter(|t| !t.trim().is_empty())
                .unwrap_or_else(|| format!("会话 {tid}"));
            Self::local_thread(tid.clone(), title)
        } else {
            Self::local_new_thread()
        }
    }

    /// Returns `true` when `(host_id, thread_id)` matches this scope exactly.
    pub fn matches_identity(&self, host_id: Option<&str>, thread_id: &str) -> bool {
        self.host_id.as_deref() == host_id && self.thread_id == thread_id
    }
}

/// Collected excerpt queued for the isolated `/btw` sidebar explain flow (`WO-120A` / `WO-120B`).
/// Collecting items performs zero network requests.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BtwQueueItem {
    pub id: String,
    pub target_item_id: String,
    pub source_start: usize,
    pub source_end: usize,
    pub quote: String,
    pub source_label: String,
    pub extra_ranges: Vec<AnnotationSourceSpan>,
    /// Optional per-excerpt follow-up question attached before sending (`WO-120B`).
    pub question: String,
}

impl BtwQueueItem {
    pub fn primary_range(&self) -> Range<usize> {
        self.source_start..self.source_end
    }

    pub fn to_jump_annotation(&self) -> DraftAnnotation {
        DraftAnnotation::new(
            self.id.clone(),
            self.target_item_id.clone(),
            self.primary_range(),
            self.quote.clone(),
            "",
        )
        .with_extra_ranges(self.extra_ranges.clone())
    }
}

/// Incoming selection payload accepted by `/btw` enqueue handlers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BtwSelectionInput {
    pub target_item_id: String,
    pub source_start: usize,
    pub source_end: usize,
    pub quote: String,
    pub source_label: Option<String>,
    pub extra_ranges: Vec<AnnotationSourceSpan>,
}

impl BtwSelectionInput {
    /// Parses a JSON payload emitted via `UiIntent::Custom { domain: "aux-212", action: "enqueue_btw_selection", .. }`.
    pub fn from_json_str(raw: &str) -> Option<Self> {
        let val: serde_json::Value = serde_json::from_str(raw).ok()?;
        let obj = val.as_object()?;
        let quote = obj.get("quote")?.as_str()?.trim().to_owned();
        if quote.is_empty() {
            return None;
        }
        let target_item_id = obj
            .get("target_item_id")
            .and_then(|v| v.as_str())
            .unwrap_or("selection")
            .to_owned();
        let source_start = obj
            .get("source_start")
            .and_then(|v| v.as_u64())
            .unwrap_or(0) as usize;
        let source_end = obj
            .get("source_end")
            .and_then(|v| v.as_u64())
            .map(|n| n as usize)
            .unwrap_or_else(|| source_start.saturating_add(quote.len()));
        let source_label = obj
            .get("source_label")
            .and_then(|v| v.as_str())
            .map(|s| s.trim().to_owned())
            .filter(|s| !s.is_empty());
        let extra_ranges = obj
            .get("extra_ranges")
            .and_then(|v| serde_json::from_value::<Vec<AnnotationSourceSpan>>(v.clone()).ok())
            .unwrap_or_default();
        Some(Self {
            target_item_id,
            source_start,
            source_end,
            quote,
            source_label,
            extra_ranges,
        })
    }
}

/// Active view stage of the right-panel `/btw` inspector (`WO-120B`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum BtwPanelMode {
    #[default]
    Queue,
    Session,
}

/// Speaker role inside an isolated `/btw` side-explain conversation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BtwMessageRole {
    User,
    Assistant,
}

/// Single message turn rendered inside the isolated `/btw` side-explain conversation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BtwChatMessage {
    pub id: String,
    pub role: BtwMessageRole,
    pub content: String,
    pub streaming: bool,
    pub error: Option<String>,
}

/// Identity tuple bound to one active in-flight `/btw` side-explain request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BtwInFlightRequest {
    pub request_id: String,
    pub host_id: Option<String>,
    pub thread_id: String,
}

/// Per-session in-memory `/btw` side-explain state (`WO-212`).
#[derive(Debug, Clone)]
pub struct BtwSessionState {
    pub owner: BtwOwnerScope,
    pub mode: BtwPanelMode,
    pub messages: Vec<BtwChatMessage>,
    pub snapshot_item_count: usize,
    pub context_snapshot: String,
    pub in_flight: Option<BtwInFlightRequest>,
    pub collected_snapshot: Vec<BtwQueueItem>,
    pub queue_question_text: String,
    pub follow_up_text: String,
    pub item_question_text: String,
    pub selected_harness: Option<HarnessKind>,
    pub excerpts_collapsed: bool,
    pub editing_item_id: Option<String>,
    pub last_prompt: Option<String>,
    pub last_error: Option<String>,
    pub next_message_seq: u64,
    pub queue_input_composing: bool,
    pub follow_up_composing: bool,
    pub item_input_composing: bool,
}

impl BtwSessionState {
    pub fn new(owner: BtwOwnerScope) -> Self {
        Self {
            owner,
            mode: BtwPanelMode::Queue,
            messages: Vec::new(),
            snapshot_item_count: 0,
            context_snapshot: String::new(),
            in_flight: None,
            collected_snapshot: Vec::new(),
            queue_question_text: String::new(),
            follow_up_text: String::new(),
            item_question_text: String::new(),
            selected_harness: None,
            excerpts_collapsed: true,
            editing_item_id: None,
            last_prompt: None,
            last_error: None,
            next_message_seq: 1,
            queue_input_composing: false,
            follow_up_composing: false,
            item_input_composing: false,
        }
    }

    pub fn has_active_session(&self) -> bool {
        !self.messages.is_empty() || self.in_flight.is_some()
    }

    pub fn is_streaming(&self) -> bool {
        self.in_flight.is_some()
    }

    pub fn in_flight_request_id(&self) -> Option<&str> {
        self.in_flight.as_ref().map(|r| r.request_id.as_str())
    }

    pub fn effective_harness(&self, fallback: HarnessKind) -> HarnessKind {
        self.selected_harness.unwrap_or(fallback)
    }

    fn alloc_message_id(&mut self, prefix: &str) -> String {
        let seq = self.next_message_seq;
        self.next_message_seq = self.next_message_seq.saturating_add(1);
        format!("btw-{prefix}-{seq}")
    }

    fn prompt_excerpts_from(items: &[BtwQueueItem]) -> Vec<BtwPromptExcerpt> {
        items
            .iter()
            .map(|item| BtwPromptExcerpt {
                source_label: item.source_label.clone(),
                quote: item.quote.clone(),
                question: (!item.question.trim().is_empty())
                    .then(|| item.question.trim().to_string()),
            })
            .collect()
    }

    fn prior_history_turns(&self) -> Vec<BtwPromptHistoryTurn> {
        self.messages
            .iter()
            .filter(|m| !m.content.trim().is_empty())
            .map(|m| BtwPromptHistoryTurn {
                is_assistant: m.role == BtwMessageRole::Assistant,
                content: m.content.clone(),
            })
            .collect()
    }

    /// Transitions from Stage 1 (`Queue`) into Stage 2 (`Session`), freezing the originating
    /// session scope, main-thread tail snapshot, and collected excerpts.
    pub fn start_explain_session(
        &mut self,
        request_id: String,
        collected: Vec<BtwQueueItem>,
        user_question: &str,
        snapshot_item_count: usize,
        context_snapshot: String,
        harness: HarnessKind,
    ) -> String {
        let excerpts = Self::prompt_excerpts_from(&collected);
        let prompt = build_btw_explain_prompt(&excerpts, user_question, &context_snapshot, &[]);

        let user_summary = format_initial_btw_user_message(&collected, user_question);
        let user_msg_id = self.alloc_message_id("u");
        let assistant_msg_id = self.alloc_message_id("a");

        self.mode = BtwPanelMode::Session;
        self.snapshot_item_count = snapshot_item_count;
        self.context_snapshot = context_snapshot;
        self.collected_snapshot = collected;
        self.selected_harness = Some(harness);
        self.excerpts_collapsed = true;
        self.editing_item_id = None;
        self.last_error = None;
        self.last_prompt = Some(prompt.clone());
        self.in_flight = Some(BtwInFlightRequest {
            request_id,
            host_id: self.owner.host_id.clone(),
            thread_id: self.owner.thread_id.clone(),
        });
        self.messages = vec![
            BtwChatMessage {
                id: user_msg_id,
                role: BtwMessageRole::User,
                content: user_summary,
                streaming: false,
                error: None,
            },
            BtwChatMessage {
                id: assistant_msg_id,
                role: BtwMessageRole::Assistant,
                content: String::new(),
                streaming: true,
                error: None,
            },
        ];
        prompt
    }

    /// Appends a multi-turn follow-up question inside Stage 2 (`Session`).
    pub fn append_follow_up(&mut self, request_id: String, question: &str) -> String {
        let trimmed = question.trim();
        let excerpts = Self::prompt_excerpts_from(&self.collected_snapshot);
        let history = self.prior_history_turns();
        let prompt = build_btw_explain_prompt(&excerpts, trimmed, &self.context_snapshot, &history);

        let user_msg_id = self.alloc_message_id("u");
        let assistant_msg_id = self.alloc_message_id("a");
        self.mode = BtwPanelMode::Session;
        self.last_error = None;
        self.last_prompt = Some(prompt.clone());
        self.in_flight = Some(BtwInFlightRequest {
            request_id,
            host_id: self.owner.host_id.clone(),
            thread_id: self.owner.thread_id.clone(),
        });
        self.messages.push(BtwChatMessage {
            id: user_msg_id,
            role: BtwMessageRole::User,
            content: trimmed.to_string(),
            streaming: false,
            error: None,
        });
        self.messages.push(BtwChatMessage {
            id: assistant_msg_id,
            role: BtwMessageRole::Assistant,
            content: String::new(),
            streaming: true,
            error: None,
        });
        prompt
    }

    /// Prepares a retry of the last failed side-explain turn without duplicating the user turn.
    pub fn prepare_retry(&mut self, request_id: String) -> Option<String> {
        let prompt = self.last_prompt.clone()?;
        self.last_error = None;
        self.in_flight = Some(BtwInFlightRequest {
            request_id,
            host_id: self.owner.host_id.clone(),
            thread_id: self.owner.thread_id.clone(),
        });
        if let Some(last) = self.messages.last_mut()
            && last.role == BtwMessageRole::Assistant
        {
            last.content.clear();
            last.streaming = true;
            last.error = None;
        } else {
            let assistant_msg_id = self.alloc_message_id("a");
            self.messages.push(BtwChatMessage {
                id: assistant_msg_id,
                role: BtwMessageRole::Assistant,
                content: String::new(),
                streaming: true,
                error: None,
            });
        }
        Some(prompt)
    }

    /// Strictly verifies `(request_id, host_id, thread_id)` before appending a streaming delta.
    pub fn apply_delta(
        &mut self,
        request_id: &str,
        host_id: Option<&str>,
        thread_id: &str,
        delta: &str,
    ) -> bool {
        let Some(ref active) = self.in_flight else {
            return false;
        };
        if active.request_id != request_id
            || active.host_id.as_deref() != host_id
            || active.thread_id != thread_id
            || delta.is_empty()
        {
            return false;
        }
        if let Some(last) = self.messages.last_mut()
            && last.role == BtwMessageRole::Assistant
        {
            last.content.push_str(delta);
            last.streaming = true;
            return true;
        }
        let assistant_msg_id = self.alloc_message_id("a");
        self.messages.push(BtwChatMessage {
            id: assistant_msg_id,
            role: BtwMessageRole::Assistant,
            content: delta.to_string(),
            streaming: true,
            error: None,
        });
        true
    }

    /// Strictly verifies `(request_id, host_id, thread_id)` before finalizing the active stream.
    pub fn apply_finished(
        &mut self,
        request_id: &str,
        host_id: Option<&str>,
        thread_id: &str,
        ok: bool,
        error: Option<String>,
    ) -> bool {
        let matches = self.in_flight.as_ref().is_some_and(|active| {
            active.request_id == request_id
                && active.host_id.as_deref() == host_id
                && active.thread_id == thread_id
        });
        if !matches {
            return false;
        }
        self.in_flight = None;
        let normalized_err = if ok {
            None
        } else {
            Some(error.unwrap_or_else(|| "旁白解释未能完成".to_string()))
        };
        self.last_error = normalized_err.clone();
        if let Some(last) = self.messages.last_mut()
            && last.role == BtwMessageRole::Assistant
        {
            last.streaming = false;
            last.error = normalized_err;
        }
        true
    }

    /// Extracts the latest non-empty assistant response for citing back into the main composer.
    pub fn latest_assistant_conclusion(&self) -> Option<String> {
        let raw = self
            .messages
            .iter()
            .rev()
            .find(|m| m.role == BtwMessageRole::Assistant && !m.content.trim().is_empty())?
            .content
            .trim();
        Some(truncate_utf8_ellipsis(raw, 480))
    }

    /// Builds a pure quote-only [`DraftAnnotation`] carrying the latest side-explain conclusion
    /// aligned with `contracts::ports::SYNTHETIC_QUOTE_BTW_CONCLUSION` (`P1-02`).
    pub fn build_conclusion_quote_annotation(
        &self,
        annotation_id: String,
    ) -> Option<DraftAnnotation> {
        if annotation_id.trim().is_empty() {
            return None;
        }
        let conclusion = self.latest_assistant_conclusion()?;
        if conclusion.trim().is_empty() {
            return None;
        }
        let len = conclusion.len();
        Some(DraftAnnotation::new(
            annotation_id,
            BTW_CONCLUSION_TARGET_ID.to_string(),
            0..len,
            conclusion,
            "",
        ))
    }

    /// Builds an explicit-target [`UiIntent::MutateDraft`] quoting this session's latest
    /// conclusion back into its **originating** main composer (`DraftTarget`), even if the user
    /// has switched to a different thread.
    pub fn build_cite_quote_intent(&self, annotation_id: String) -> Option<UiIntent> {
        let quote_ann = self.build_conclusion_quote_annotation(annotation_id)?;
        Some(UiIntent::MutateDraft {
            target_owner: self.owner.draft_target.clone().into_target_owner(),
            expected_version: None,
            mutation: DraftMutation::UpsertAnnotation(quote_ann),
        })
    }

    /// Builds an explicit-target [`UiIntent::MutateDraft`] inserting this session's latest
    /// conclusion into its **originating** main composer's draft text (preserving existing text).
    pub fn build_insert_text_intent(&self, existing_origin_text: &str) -> Option<UiIntent> {
        let conclusion = self.latest_assistant_conclusion()?;
        let mut next = existing_origin_text.to_owned();
        if !next.is_empty() && !next.ends_with('\n') {
            next.push_str("\n\n");
        }
        next.push_str(&conclusion);
        Some(UiIntent::MutateDraft {
            target_owner: self.owner.draft_target.clone().into_target_owner(),
            expected_version: None,
            mutation: DraftMutation::SetText(next),
        })
    }

    /// Clears the side-explain session back to an empty Stage 1 (`Queue`) state and returns any
    /// in-flight `request_id` that must be cancelled via `UiCommand::CancelBtwSideExplain`.
    pub fn reset_and_clear(&mut self) -> Option<String> {
        let cancelled = self.in_flight.take().map(|r| r.request_id);
        self.mode = BtwPanelMode::Queue;
        self.messages.clear();
        self.snapshot_item_count = 0;
        self.context_snapshot.clear();
        self.collected_snapshot.clear();
        self.queue_question_text.clear();
        self.follow_up_text.clear();
        self.item_question_text.clear();
        self.excerpts_collapsed = true;
        self.editing_item_id = None;
        self.last_prompt = None;
        self.last_error = None;
        cancelled
    }
}

/// Action returned when submitting, retrying, or cancelling a `/btw` request.
#[derive(Debug, Clone, PartialEq)]
pub struct BtwDispatchPlan {
    pub cancel_request_id: Option<String>,
    pub ask_command: Option<UiCommand>,
}

/// Result of routing a `CoreEvent::BtwExplainDelta` or `CoreEvent::BtwExplainFinished`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BtwReplyDisposition {
    /// Matched active `(request_id, host_id, thread_id)` and applied to the owning session.
    Applied { owner_key: String },
    /// Dropped because `request_id` was unknown/superseded/cancelled or `(host_id, thread_id)` mismatched.
    DroppedStaleOrWrongSession,
}

/// Manages per-session `/btw` queues, isolated side sessions, and strict in-flight request routing.
#[derive(Debug, Default)]
pub struct BtwManager {
    pub queues: BTreeMap<String, Vec<BtwQueueItem>>,
    pub sessions: BTreeMap<String, BtwSessionState>,
    /// Strictly maps active `request_id -> (storage_key, host_id, thread_id)` so cross-session
    /// and late replies are verified before touching any session state.
    in_flight_owners: BTreeMap<String, (String, Option<String>, String)>,
    /// Optional explicit pinned session key when user inspects a specific `/btw` session across
    /// thread switches (by default follows active session).
    pub pinned_view_owner_key: Option<String>,
    /// Last cached selection payload pushed by transcript/selection layers before `SendToBtw`.
    pub pending_selection: Option<BtwSelectionInput>,
    /// Toast ID emitted by `ACTION_ENQUEUE_BTW_SELECTION` to prevent double-handling on the same
    /// `TriggerSelectionAction(SendToBtw)` broadcast (`P1-04`).
    pub last_enqueue_toast_id: Option<u64>,
    next_item_seq: u64,
    next_request_seq: u64,
    next_cite_seq: u64,
}

impl BtwManager {
    pub fn new() -> Self {
        Self {
            queues: BTreeMap::new(),
            sessions: BTreeMap::new(),
            in_flight_owners: BTreeMap::new(),
            pinned_view_owner_key: None,
            pending_selection: None,
            last_enqueue_toast_id: None,
            next_item_seq: 1,
            next_request_seq: 1,
            next_cite_seq: 1,
        }
    }

    fn alloc_item_id(&mut self) -> String {
        let seq = self.next_item_seq;
        self.next_item_seq = self.next_item_seq.saturating_add(1);
        format!("btw-item-{seq}")
    }

    fn alloc_request_id(&mut self) -> String {
        let seq = self.next_request_seq;
        self.next_request_seq = self.next_request_seq.saturating_add(1);
        format!("btw-req-{seq}")
    }

    pub fn alloc_cite_annotation_id(&mut self) -> String {
        let seq = self.next_cite_seq;
        self.next_cite_seq = self.next_cite_seq.saturating_add(1);
        format!("btw-cite-{seq}")
    }

    /// Resolves which session key should be displayed in the `/btw` panel for `active_scope`.
    pub fn displayed_owner_key(&self, active_scope: &BtwOwnerScope) -> String {
        if let Some(ref pinned) = self.pinned_view_owner_key
            && self.sessions.contains_key(pinned)
        {
            return pinned.clone();
        }
        active_scope.storage_key()
    }

    pub fn ensure_session(&mut self, scope: &BtwOwnerScope) -> &mut BtwSessionState {
        let key = scope.storage_key();
        self.sessions
            .entry(key)
            .or_insert_with(|| BtwSessionState::new(scope.clone()))
    }

    pub fn queue_for(&self, owner_key: &str) -> &[BtwQueueItem] {
        self.queues.get(owner_key).map(Vec::as_slice).unwrap_or(&[])
    }

    pub fn session_for(&self, owner_key: &str) -> Option<&BtwSessionState> {
        self.sessions.get(owner_key)
    }

    pub fn session_for_mut(&mut self, owner_key: &str) -> Option<&mut BtwSessionState> {
        self.sessions.get_mut(owner_key)
    }

    /// Enqueues an excerpt into `scope`'s queue with deduplication and zero network requests.
    /// Returns `(total_count, was_duplicate)`.
    pub fn enqueue_selection(
        &mut self,
        scope: &BtwOwnerScope,
        model: &WorkbenchStore,
        selection: BtwSelectionInput,
    ) -> (usize, bool) {
        let key = scope.storage_key();
        let source_label = selection
            .source_label
            .filter(|s| !s.trim().is_empty())
            .or_else(|| resolve_selection_source_label(model, &selection.target_item_id))
            .unwrap_or_else(|| "会话摘录".to_owned());

        let item_id = self.alloc_item_id();
        let queue = self.queues.entry(key.clone()).or_default();
        let duplicate = queue.iter().any(|existing| {
            existing.target_item_id == selection.target_item_id
                && existing.source_start == selection.source_start
                && existing.source_end == selection.source_end
                && existing.quote == selection.quote
        });

        let total = if duplicate {
            queue.len()
        } else {
            queue.push(BtwQueueItem {
                id: item_id,
                target_item_id: selection.target_item_id,
                source_start: selection.source_start,
                source_end: selection.source_end,
                quote: selection.quote,
                source_label,
                extra_ranges: selection.extra_ranges,
                question: String::new(),
            });
            queue.len()
        };

        let sess = self.ensure_session(scope);
        sess.mode = BtwPanelMode::Queue;
        self.pinned_view_owner_key = None;
        (total, duplicate)
    }

    pub fn remove_queue_item(&mut self, owner_key: &str, item_id: &str) -> bool {
        let Some(list) = self.queues.get_mut(owner_key) else {
            return false;
        };
        let before = list.len();
        list.retain(|it| it.id != item_id);
        let removed = list.len() != before;
        if list.is_empty() {
            self.queues.remove(owner_key);
        }
        if removed
            && let Some(sess) = self.sessions.get_mut(owner_key)
            && sess.editing_item_id.as_deref() == Some(item_id)
        {
            sess.editing_item_id = None;
            sess.item_question_text.clear();
        }
        removed
    }

    pub fn clear_queue(&mut self, owner_key: &str) -> bool {
        let removed = self
            .queues
            .get_mut(owner_key)
            .map(|list| {
                let had = !list.is_empty();
                list.clear();
                had
            })
            .unwrap_or(false);
        if let Some(sess) = self.sessions.get_mut(owner_key) {
            sess.editing_item_id = None;
            sess.item_question_text.clear();
        }
        removed
    }

    pub fn begin_edit_item_question(&mut self, scope: &BtwOwnerScope, item_id: String) {
        let key = scope.storage_key();
        let existing_q = self
            .queues
            .get(&key)
            .and_then(|list| list.iter().find(|it| it.id == item_id))
            .map(|it| it.question.clone())
            .unwrap_or_default();
        let sess = self.ensure_session(scope);
        sess.editing_item_id = Some(item_id);
        sess.item_question_text = existing_q;
    }

    pub fn commit_item_question(&mut self, owner_key: &str) -> bool {
        let Some(sess) = self.sessions.get_mut(owner_key) else {
            return false;
        };
        let Some(editing_id) = sess.editing_item_id.take() else {
            return false;
        };
        let text = sess.item_question_text.trim().to_owned();
        sess.item_question_text.clear();
        if let Some(list) = self.queues.get_mut(owner_key)
            && let Some(item) = list.iter_mut().find(|it| it.id == editing_id)
        {
            item.question = text;
            return true;
        }
        false
    }

    /// Starts Stage 2 (`Session`) for `scope`, freezing its originating [`BtwOwnerScope`] and
    /// tail snapshot, returning the exact `CancelBtwSideExplain` / `AskBtwSideExplain` plan.
    pub fn start_explain(
        &mut self,
        scope: &BtwOwnerScope,
        model: &WorkbenchStore,
    ) -> Option<BtwDispatchPlan> {
        let key = scope.storage_key();
        self.ensure_session(scope);
        let _ = self.commit_item_question(&key);

        let collected = self.queues.get(&key).cloned().unwrap_or_default();
        let user_question = self
            .sessions
            .get(&key)
            .map(|s| s.queue_question_text.trim().to_owned())
            .unwrap_or_default();
        if collected.is_empty() && user_question.is_empty() {
            return None;
        }

        let cancel_request_id = self
            .sessions
            .get_mut(&key)
            .and_then(|s| s.in_flight.take())
            .map(|req| {
                self.in_flight_owners.remove(&req.request_id);
                req.request_id
            });

        let (snapshot_count, context_snapshot) =
            build_main_thread_context_snapshot(model.active_display_thread());
        let fallback_harness = model.active_harness();
        let workspace_path = active_session_local_path(model);
        let request_id = self.alloc_request_id();

        let (harness, prompt) = {
            let sess = self.ensure_session(scope);
            // Freeze the originating scope at explain start so later thread switches keep origin intact.
            sess.owner = scope.clone();
            let harness = sess.effective_harness(fallback_harness);
            let prompt = sess.start_explain_session(
                request_id.clone(),
                collected,
                &user_question,
                snapshot_count,
                context_snapshot,
                harness,
            );
            sess.queue_question_text.clear();
            (harness, prompt)
        };
        let model_id = active_btw_model_for(model, harness);

        self.in_flight_owners.insert(
            request_id.clone(),
            (key, scope.host_id.clone(), scope.thread_id.clone()),
        );

        Some(BtwDispatchPlan {
            cancel_request_id,
            ask_command: Some(UiCommand::AskBtwSideExplain {
                request_id,
                thread_id: scope.thread_id.clone(),
                workspace_path,
                harness,
                model_id,
                prompt,
            }),
        })
    }

    /// Submits a multi-turn follow-up inside the displayed `/btw` session (`owner_key`).
    pub fn submit_follow_up(
        &mut self,
        owner_key: &str,
        model: &WorkbenchStore,
    ) -> Option<BtwDispatchPlan> {
        let (is_streaming, question, scope) = {
            let sess = self.sessions.get(owner_key)?;
            (
                sess.is_streaming(),
                sess.follow_up_text.trim().to_owned(),
                sess.owner.clone(),
            )
        };
        if is_streaming || question.is_empty() {
            return None;
        }

        let request_id = self.alloc_request_id();
        let fallback_harness = model.active_harness();
        let workspace_path = active_session_local_path(model);
        let (harness, prompt) = {
            let sess = self.sessions.get_mut(owner_key)?;
            let harness = sess.effective_harness(fallback_harness);
            let prompt = sess.append_follow_up(request_id.clone(), &question);
            sess.follow_up_text.clear();
            (harness, prompt)
        };
        let model_id = active_btw_model_for(model, harness);

        self.in_flight_owners.insert(
            request_id.clone(),
            (
                owner_key.to_owned(),
                scope.host_id.clone(),
                scope.thread_id.clone(),
            ),
        );

        Some(BtwDispatchPlan {
            cancel_request_id: None,
            ask_command: Some(UiCommand::AskBtwSideExplain {
                request_id,
                thread_id: scope.thread_id,
                workspace_path,
                harness,
                model_id,
                prompt,
            }),
        })
    }

    /// Retries the last failed turn inside `owner_key`.
    pub fn retry_explain(
        &mut self,
        owner_key: &str,
        model: &WorkbenchStore,
    ) -> Option<BtwDispatchPlan> {
        let (is_streaming, scope) = {
            let sess = self.sessions.get(owner_key)?;
            (sess.is_streaming(), sess.owner.clone())
        };
        if is_streaming {
            return None;
        }

        let request_id = self.alloc_request_id();
        let fallback_harness = model.active_harness();
        let workspace_path = active_session_local_path(model);
        let (harness, prompt) = {
            let sess = self.sessions.get_mut(owner_key)?;
            let harness = sess.effective_harness(fallback_harness);
            let prompt = sess.prepare_retry(request_id.clone())?;
            (harness, prompt)
        };
        let model_id = active_btw_model_for(model, harness);

        self.in_flight_owners.insert(
            request_id.clone(),
            (
                owner_key.to_owned(),
                scope.host_id.clone(),
                scope.thread_id.clone(),
            ),
        );

        Some(BtwDispatchPlan {
            cancel_request_id: None,
            ask_command: Some(UiCommand::AskBtwSideExplain {
                request_id,
                thread_id: scope.thread_id,
                workspace_path,
                harness,
                model_id,
                prompt,
            }),
        })
    }

    /// Stops an in-flight `/btw` stream for `owner_key` and returns the cancelled `request_id`.
    pub fn stop_explain(&mut self, owner_key: &str) -> Option<String> {
        let (req_id, host_id, thread_id) = {
            let sess = self.sessions.get(owner_key)?;
            let req = sess.in_flight.as_ref()?;
            (
                req.request_id.clone(),
                req.host_id.clone(),
                req.thread_id.clone(),
            )
        };
        self.in_flight_owners.remove(&req_id);
        if let Some(sess) = self.sessions.get_mut(owner_key) {
            let _ = sess.apply_finished(
                &req_id,
                host_id.as_deref(),
                &thread_id,
                false,
                Some("已停止旁白解释".to_owned()),
            );
        }
        Some(req_id)
    }

    /// Closes and clears the `/btw` session and queue for `owner_key`, returning any cancelled ID.
    pub fn close_and_clear(&mut self, owner_key: &str) -> Option<String> {
        let cancelled = self
            .sessions
            .get_mut(owner_key)
            .and_then(BtwSessionState::reset_and_clear);
        if let Some(ref req_id) = cancelled {
            self.in_flight_owners.remove(req_id);
        }
        self.queues.remove(owner_key);
        if self.pinned_view_owner_key.as_deref() == Some(owner_key) {
            self.pinned_view_owner_key = None;
        }
        cancelled
    }

    /// Strictly verifies `(request_id, host_id, thread_id)` before applying a streaming delta.
    ///
    /// - Unknown / superseded / cancelled `request_id` -> dropped.
    /// - Mismatched `host_id` or `thread_id` -> dropped.
    /// - Valid reply for another session while user views session B -> applied ONLY to owning
    ///   session A, never contaminating session B.
    pub fn handle_delta_with_host(
        &mut self,
        request_id: &str,
        host_id: Option<&str>,
        thread_id: &str,
        delta: &str,
    ) -> BtwReplyDisposition {
        let Some((owner_key, expected_host, expected_thread)) =
            self.in_flight_owners.get(request_id).cloned()
        else {
            return BtwReplyDisposition::DroppedStaleOrWrongSession;
        };
        if expected_host.as_deref() != host_id || expected_thread != thread_id {
            return BtwReplyDisposition::DroppedStaleOrWrongSession;
        }
        let applied = self.sessions.get_mut(&owner_key).is_some_and(|sess| {
            sess.apply_delta(request_id, expected_host.as_deref(), thread_id, delta)
        });
        if applied {
            BtwReplyDisposition::Applied { owner_key }
        } else {
            BtwReplyDisposition::DroppedStaleOrWrongSession
        }
    }

    /// Strictly verifies `(request_id, host_id, thread_id)` before finalizing an active stream.
    pub fn handle_finished_with_host(
        &mut self,
        request_id: &str,
        host_id: Option<&str>,
        thread_id: &str,
        ok: bool,
        error: Option<String>,
    ) -> BtwReplyDisposition {
        let Some((owner_key, expected_host, expected_thread)) =
            self.in_flight_owners.get(request_id).cloned()
        else {
            return BtwReplyDisposition::DroppedStaleOrWrongSession;
        };
        if expected_host.as_deref() != host_id || expected_thread != thread_id {
            return BtwReplyDisposition::DroppedStaleOrWrongSession;
        }
        self.in_flight_owners.remove(request_id);
        let applied = self.sessions.get_mut(&owner_key).is_some_and(|sess| {
            sess.apply_finished(request_id, expected_host.as_deref(), thread_id, ok, error)
        });
        if applied {
            BtwReplyDisposition::Applied { owner_key }
        } else {
            BtwReplyDisposition::DroppedStaleOrWrongSession
        }
    }

    /// Routes a `CoreEvent` from `CoreRuntime` (`BtwExplainDelta` / `BtwExplainFinished`) by
    /// verifying `request_id` AND `thread_id` against the registered `(host_id, thread_id)` owner.
    pub fn observe_core_event(&mut self, event: &CoreEvent) -> Option<BtwReplyDisposition> {
        match event {
            CoreEvent::BtwExplainDelta {
                request_id,
                thread_id,
                delta,
            } => {
                let expected_host = self
                    .in_flight_owners
                    .get(request_id)
                    .map(|(_, h, _)| h.clone())?;
                Some(self.handle_delta_with_host(
                    request_id,
                    expected_host.as_deref(),
                    thread_id,
                    delta,
                ))
            }
            CoreEvent::BtwExplainFinished {
                request_id,
                thread_id,
                ok,
                error,
            } => {
                let expected_host = self
                    .in_flight_owners
                    .get(request_id)
                    .map(|(_, h, _)| h.clone())?;
                Some(self.handle_finished_with_host(
                    request_id,
                    expected_host.as_deref(),
                    thread_id,
                    *ok,
                    error.clone(),
                ))
            }
            _ => None,
        }
    }

    /// Builds an explicit-target `UiIntent::MutateDraft` citing the latest conclusion of
    /// `owner_key` back to its **originating** session (`DraftTarget`).
    pub fn build_cite_conclusion_intent(&mut self, owner_key: &str) -> Option<UiIntent> {
        let ann_id = self.alloc_cite_annotation_id();
        self.sessions
            .get(owner_key)
            .and_then(|s| s.build_cite_quote_intent(ann_id))
    }

    /// Builds an explicit-target `UiIntent::MutateDraft` inserting the latest conclusion text
    /// of `owner_key` into its **originating** session's draft text (never into a newly switched
    /// unrelated thread).
    pub fn build_insert_conclusion_text_intent(
        &self,
        owner_key: &str,
        model: &WorkbenchStore,
    ) -> Option<UiIntent> {
        let sess = self.sessions.get(owner_key)?;
        let origin_key = match &sess.owner.draft_target {
            DraftTarget::LocalNewThread => None,
            DraftTarget::Thread(k) => Some(k.as_str()),
            DraftTarget::Current => return None,
        };
        let existing_text = model.draft_payload_for(origin_key).text;
        sess.build_insert_text_intent(&existing_text)
    }
}

/// Captures a bounded, strictly read-only tail snapshot of the active main thread at the moment
/// the user explicitly clicks「发送并打开侧边解释」.
pub fn build_main_thread_context_snapshot(thread: Option<&ThreadSummary>) -> (usize, String) {
    let Some(thread) = thread else {
        return (0, String::new());
    };
    let count = thread.total_transcript_items.max(thread.transcript.len());
    let mut snippets: Vec<String> = Vec::new();
    let mut total_bytes = 0usize;

    for item in thread.transcript.iter().rev() {
        if snippets.len() >= MAX_SNAPSHOT_TAIL_ITEMS || total_bytes >= MAX_SNAPSHOT_TOTAL_BYTES {
            break;
        }
        let formatted = match item {
            TranscriptItem::UserMessage { content, .. } if !content.trim().is_empty() => {
                let body = truncate_utf8_ellipsis(content.trim(), MAX_SNAPSHOT_ITEM_BYTES);
                Some(format!("[用户] {body}"))
            }
            TranscriptItem::AssistantMessage { content, .. } if !content.trim().is_empty() => {
                let body = truncate_utf8_ellipsis(content.trim(), MAX_SNAPSHOT_ITEM_BYTES);
                Some(format!("[助手] {body}"))
            }
            TranscriptItem::ToolCall(rec) => {
                let summary = truncate_utf8_ellipsis(&rec.collapsed_summary(), 200);
                if summary.is_empty() {
                    None
                } else {
                    Some(format!("[工具 {}] {summary}", rec.tool_name))
                }
            }
            _ => None,
        };
        if let Some(line) = formatted {
            let add_len = line.len().saturating_add(1);
            if total_bytes.saturating_add(add_len) > MAX_SNAPSHOT_TOTAL_BYTES
                && !snippets.is_empty()
            {
                break;
            }
            total_bytes = total_bytes.saturating_add(add_len);
            snippets.push(line);
        }
    }

    snippets.reverse();
    (count, snippets.join("\n"))
}

pub(crate) fn resolve_selection_source_label_for_scope(
    model: &WorkbenchStore,
    scope: &BtwOwnerScope,
    target_item_id: &str,
    item_seq: Option<i64>,
) -> Option<String> {
    let thread_opt: Option<&ThreadSummary> = if let Some(ref host_id) = scope.host_id {
        model
            .active_remote_thread
            .as_ref()
            .filter(|r| r.host_id == *host_id && r.summary.thread_id == scope.thread_id)
            .map(|r| &r.thread)
    } else {
        model
            .threads
            .iter()
            .find(|t| t.id == scope.thread_id)
            .or_else(|| {
                model
                    .viewing_archived_thread
                    .as_ref()
                    .filter(|t| t.id == scope.thread_id)
            })
            .or_else(|| model.active_display_thread())
    };
    thread_opt
        .and_then(|thread| {
            thread.transcript.iter().enumerate().find_map(|(ix, item)| {
                if item.id() != target_item_id {
                    return None;
                }
                let role = match item {
                    TranscriptItem::UserMessage { .. } => "你",
                    TranscriptItem::AssistantMessage { .. } => "助手",
                    _ => "消息",
                };
                Some(format!("{role} · 第 {} 条", ix + 1))
            })
        })
        .or_else(|| {
            parse_file_preview_annotation_target(target_item_id)
                .map(|path| format!("文件 · {path}"))
        })
        .or_else(|| item_seq.map(|seq| format!("消息 · #{seq}")))
}

fn resolve_selection_source_label(model: &WorkbenchStore, target_item_id: &str) -> Option<String> {
    model
        .active_display_thread()
        .and_then(|thread| {
            thread.transcript.iter().enumerate().find_map(|(ix, item)| {
                if item.id() != target_item_id {
                    return None;
                }
                let role = match item {
                    TranscriptItem::UserMessage { .. } => "你",
                    TranscriptItem::AssistantMessage { .. } => "助手",
                    _ => "消息",
                };
                Some(format!("{role} · 第 {} 条", ix + 1))
            })
        })
        .or_else(|| {
            parse_file_preview_annotation_target(target_item_id)
                .map(|path| format!("文件 · {path}"))
        })
}

fn active_session_local_path(model: &WorkbenchStore) -> Option<String> {
    if model.is_remote_composer_target() {
        return None;
    }
    model
        .active_thread_workspace()
        .or_else(|| model.active_workspace())
        .map(|ws| ws.path.clone())
        .filter(|p| !p.trim().is_empty())
}

fn active_btw_model_for(model: &WorkbenchStore, harness: HarnessKind) -> Option<String> {
    let thread = model.active_display_thread()?;
    if thread.harness == harness {
        thread
            .model_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
    } else {
        None
    }
}

fn format_initial_btw_user_message(collected: &[BtwQueueItem], user_question: &str) -> String {
    let q = user_question.trim();
    let mut out = String::new();
    if !collected.is_empty() {
        out.push_str(&format!("请解释以下 {} 个片段", collected.len()));
        if !q.is_empty() {
            out.push_str("：");
            out.push_str(q);
        }
        for (idx, item) in collected.iter().enumerate() {
            let preview = truncate_utf8_ellipsis(item.quote.trim(), 72);
            out.push_str(&format!("\n[{}] {}", idx + 1, preview));
            if !item.question.trim().is_empty() {
                out.push_str(&format!(" — 追问：{}", item.question.trim()));
            }
        }
    } else if !q.is_empty() {
        out.push_str(q);
    } else {
        out.push_str("请基于主会话上下文给出简明解释");
    }
    out
}

pub(crate) fn truncate_utf8_ellipsis(input: &str, max_bytes: usize) -> String {
    let trimmed = input.trim();
    if trimmed.len() <= max_bytes {
        return trimmed.to_string();
    }
    let mut end = max_bytes;
    while end > 0 && !trimmed.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}…", trimmed[..end].trim_end())
}

pub(crate) fn show_aux_toast_returning_id(
    ui: &UiStore,
    tone: ToastTone,
    msg: impl Into<String>,
) -> u64 {
    let id = ui.toast.borrow_mut().show(tone, msg);
    ui.signals.toast_action.set(None);
    ui.schedule_toast_expiry(id, TOAST_DEFAULT_DURATION);
    let next = ui.signals.toast_rev.get_untracked().saturating_add(1);
    ui.signals.toast_rev.set(next);
    id
}

pub(crate) fn show_aux_toast(ui: &UiStore, tone: ToastTone, msg: impl Into<String>) {
    let _ = show_aux_toast_returning_id(ui, tone, msg);
}

fn dispatch_btw_plan(cx: &FeatureCtx, plan: BtwDispatchPlan) {
    if let Some(cancel_id) = plan.cancel_request_id {
        cx.dispatch(UiIntent::DispatchCore(Box::new(
            UiCommand::CancelBtwSideExplain {
                request_id: cancel_id,
            },
        )));
    }
    if let Some(ask_cmd) = plan.ask_command {
        cx.dispatch(UiIntent::DispatchCore(Box::new(ask_cmd)));
    }
}

/// Renders the two-stage `/btw` sidebar explain panel with zero `< 15px` UI text and fine-grained
/// reactive subscriptions (`aux_rev`, `active_thread`, `composer_rev`, `workspace_rev`, `theme_mode`,
/// and `btw_structure_rev` — strictly NEVER subscribing to `btw_stream_rev` at the outer list level,
/// `P1-15`).
pub fn render_btw_view(
    cx: &FeatureCtx,
    ctrl: Rc<std::cell::RefCell<super::AuxController>>,
) -> AnyElement {
    let cx_dyn = cx.clone();
    dynamic(move || {
        let _ = cx_dyn.store.signals.aux_rev.get();
        let _ = cx_dyn.store.signals.active_thread.get();
        let _ = cx_dyn.store.signals.composer_rev.get();
        let _ = cx_dyn.store.signals.workspace_rev.get();
        let _ = cx_dyn.store.signals.theme_mode.get();
        let btw_structure_rev = ctrl.borrow().btw_structure_rev;
        let _ = btw_structure_rev.get();

        let theme = current_theme();
        let (active_scope, active_harness, main_msg_count) = {
            let model = cx_dyn.store.model.borrow();
            let scope = BtwOwnerScope::from_store(&model);
            let harness = model.active_harness();
            let msg_count = model
                .active_display_thread()
                .map(|t| t.total_transcript_items.max(t.transcript.len()))
                .unwrap_or(0);
            (scope, harness, msg_count)
        };

        let (owner_key, items, session_snapshot) = {
            let guard = ctrl.borrow();
            let key = guard.btw.displayed_owner_key(&active_scope);
            let items = guard.btw.queue_for(&key).to_vec();
            let sess = guard.btw.session_for(&key).cloned();
            (key, items, sess)
        };

        let mode = session_snapshot
            .as_ref()
            .map(|s| s.mode)
            .unwrap_or(BtwPanelMode::Queue);

        match mode {
            BtwPanelMode::Queue => render_btw_queue_stage(
                &cx_dyn,
                &theme,
                Rc::clone(&ctrl),
                active_scope,
                owner_key,
                active_harness,
                main_msg_count,
                items,
                session_snapshot,
            ),
            BtwPanelMode::Session => render_btw_session_stage(
                &cx_dyn,
                &theme,
                Rc::clone(&ctrl),
                active_scope,
                owner_key,
                active_harness,
                session_snapshot,
            ),
        }
    })
    .into_element()
}

fn ui_font_size(theme: &NshTheme) -> Points {
    px(theme.typo.ui_size.max(BTW_MIN_UI_FONT_PX))
}

#[allow(clippy::too_many_arguments)]
fn render_btw_queue_stage(
    cx: &FeatureCtx,
    theme: &NshTheme,
    ctrl: Rc<std::cell::RefCell<super::AuxController>>,
    active_scope: BtwOwnerScope,
    owner_key: String,
    fallback_harness: HarnessKind,
    main_msg_count: usize,
    items: Vec<BtwQueueItem>,
    session: Option<BtwSessionState>,
) -> AnyElement {
    let aside = theme.aside_accent();
    let aside_soft = theme.aside_soft();
    let aside_border = theme.aside_border();
    let dark_ink = Hsla::from(rgb(0x18181B));
    let font_px = ui_font_size(theme);
    let hover_bg = theme.hover;

    let selected_harness = session
        .as_ref()
        .map(|s| s.effective_harness(fallback_harness))
        .unwrap_or(fallback_harness);
    let has_active_session = session
        .as_ref()
        .is_some_and(BtwSessionState::has_active_session);
    let session_streaming = session.as_ref().is_some_and(BtwSessionState::is_streaming);
    let editing_item_id = session.as_ref().and_then(|s| s.editing_item_id.clone());
    let queue_question_value = session
        .as_ref()
        .map(|s| s.queue_question_text.clone())
        .unwrap_or_default();
    let item_question_value = session
        .as_ref()
        .map(|s| s.item_question_text.clone())
        .unwrap_or_default();
    let can_send = !items.is_empty() || !queue_question_value.trim().is_empty();

    let mut queue_list = scroll()
        .test_id("btw-queue-scroll-list")
        .flex_1()
        .min_h(px(0.))
        .px(px(14.))
        .py(px(12.))
        .flex()
        .flex_col()
        .gap(px(10.));

    if items.is_empty() {
        queue_list = queue_list.child(
            view()
                .test_id("btw-queue-empty")
                .mt(px(10.))
                .px(px(14.))
                .py(px(16.))
                .rounded(px(10.))
                .bg(theme.bg)
                .border_1()
                .border_color(aside_border)
                .flex()
                .flex_col()
                .items_center()
                .gap(px(8.))
                .child(
                    text("解释队列为空")
                        .text_size(font_px)
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(theme.text),
                )
                .child(
                    text("在对话中划词点击「侧栏解释」(B) 收集片段，或直接在下方输入问题发起旁白解释。")
                        .text_size(font_px)
                        .text_color(theme.text_faint)
                        .whitespace_normal(),
                ),
        );
    } else {
        for (idx, item) in items.iter().enumerate() {
            let is_editing = editing_item_id.as_deref() == Some(item.id.as_str());
            let quote_preview = truncate_utf8_ellipsis(&item.quote, 220);
            let source_label = item.source_label.clone();
            let item_question = item.question.clone();

            let cx_jump = cx.clone();
            let jump_host = active_scope.host_id.clone();
            let jump_thread = active_scope.thread_id.clone();
            let jump_item_id = item.target_item_id.clone();
            let jump_ann_id = item.id.clone();

            let ctrl_ask = Rc::clone(&ctrl);
            let scope_ask = active_scope.clone();
            let key_ask = owner_key.clone();
            let edit_id = item.id.clone();

            let ctrl_rm = Rc::clone(&ctrl);
            let key_rm = owner_key.clone();
            let rm_id = item.id.clone();

            let ctrl_inline_edit = Rc::clone(&ctrl);
            let scope_inline_edit = active_scope.clone();
            let inline_edit_id = item.id.clone();

            let mut card = view()
                .key(SharedString::from(format!("btw-q-{}", item.id)))
                .test_id(&format!("btw-queue-item-{idx}"))
                .w_full()
                .p(px(10.))
                .rounded(px(10.))
                .bg(theme.bg)
                .border_1()
                .border_color(if is_editing {
                    aside_border
                } else {
                    theme.line_strong
                })
                .flex()
                .flex_col()
                .gap(px(8.))
                .child(
                    view()
                        .flex()
                        .flex_row()
                        .items_center()
                        .justify_between()
                        .gap(px(6.))
                        .child(
                            view()
                                .test_id(&format!("btn-btw-jump-{idx}"))
                                .flex_1()
                                .min_w(px(0.))
                                .cursor_pointer()
                                .flex()
                                .flex_row()
                                .items_center()
                                .gap(px(6.))
                                .on_press(move || {
                                    cx_jump.dispatch(UiIntent::RevealAnnotation {
                                        host_id: jump_host.clone(),
                                        thread_id: jump_thread.clone(),
                                        item_id: jump_item_id.clone(),
                                        annotation_id: jump_ann_id.clone(),
                                    });
                                })
                                .child(
                                    view()
                                        .min_w(px(22.))
                                        .h(px(22.))
                                        .px(px(5.))
                                        .rounded(px(5.))
                                        .bg(aside)
                                        .flex()
                                        .items_center()
                                        .justify_center()
                                        .flex_shrink_0()
                                        .child(
                                            text(SharedString::from(format!("{}", idx + 1)))
                                                .text_size(font_px)
                                                .font_weight(FontWeight::BOLD)
                                                .text_color(dark_ink),
                                        ),
                                )
                                .child(
                                    text(SharedString::from(format!("{source_label} ↗")))
                                        .text_size(font_px)
                                        .text_color(theme.text_muted)
                                        .truncate(),
                                ),
                        )
                        .child(
                            view()
                                .flex()
                                .flex_row()
                                .items_center()
                                .gap(px(4.))
                                .flex_shrink_0()
                                .child(
                                    view()
                                        .test_id(&format!("btn-btw-ask-{idx}"))
                                        .h(px(28.))
                                        .px(px(8.))
                                        .rounded(theme.r_chip)
                                        .bg(if is_editing || !item_question.trim().is_empty() {
                                            aside_soft
                                        } else {
                                            theme.raised
                                        })
                                        .cursor_pointer()
                                        .hover(move |s| s.bg(hover_bg))
                                        .flex()
                                        .items_center()
                                        .justify_center()
                                        .on_press(move || {
                                            let mut guard = ctrl_ask.borrow_mut();
                                            if is_editing {
                                                let _ = guard.btw.commit_item_question(&key_ask);
                                            } else {
                                                guard.btw.begin_edit_item_question(
                                                    &scope_ask,
                                                    edit_id.clone(),
                                                );
                                            }
                                            guard.bump_btw_structure();
                                        })
                                        .child(
                                            text(if is_editing { "确定" } else { "追问" })
                                                .text_size(font_px)
                                                .text_color(
                                                    if is_editing
                                                        || !item_question.trim().is_empty()
                                                    {
                                                        aside
                                                    } else {
                                                        theme.text_muted
                                                    },
                                                ),
                                        ),
                                )
                                .child(
                                    view()
                                        .test_id(&format!("btn-btw-remove-{idx}"))
                                        .w(px(28.))
                                        .h(px(28.))
                                        .rounded(theme.r_chip)
                                        .cursor_pointer()
                                        .hover(move |s| s.bg(hover_bg))
                                        .flex()
                                        .items_center()
                                        .justify_center()
                                        .on_press(move || {
                                            let mut guard = ctrl_rm.borrow_mut();
                                            if guard.btw.remove_queue_item(&key_rm, &rm_id) {
                                                guard.bump_btw_structure();
                                            }
                                        })
                                        .child(
                                            text("×")
                                                .text_size(font_px)
                                                .text_color(theme.text_muted),
                                        ),
                                ),
                        ),
                )
                .child(
                    view()
                        .pl(px(8.))
                        .border_l(px(2.))
                        .border_l_color(aside_border)
                        .child(
                            text(SharedString::from(quote_preview))
                                .text_size(font_px)
                                .text_color(theme.text)
                                .whitespace_normal(),
                        ),
                );

            if is_editing {
                let ctrl_chg = Rc::clone(&ctrl);
                let scope_chg = active_scope.clone();
                let ctrl_comp = Rc::clone(&ctrl);
                let scope_comp = active_scope.clone();
                let ctrl_sub = Rc::clone(&ctrl);
                let key_sub = owner_key.clone();
                let ctrl_save = Rc::clone(&ctrl);
                let key_save = owner_key.clone();

                card = card.child(
                    view()
                        .mt(px(2.))
                        .px(px(8.))
                        .py(px(6.))
                        .rounded(px(8.))
                        .bg(theme.panel)
                        .border_1()
                        .border_color(aside_border)
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(6.))
                        .child(
                            input()
                                .test_id(&format!("input-btw-item-question-{idx}"))
                                .flex_1()
                                .min_w(px(0.))
                                .value(item_question_value.clone())
                                .placeholder("针对该片段补充追问，回车确认…")
                                .placeholder_color(theme.text_faint)
                                .text_size(font_px)
                                .text_color(theme.text)
                                .on_composition_change(move |comp: &Composition| {
                                    let mut guard = ctrl_comp.borrow_mut();
                                    guard.btw.ensure_session(&scope_comp).item_input_composing =
                                        comp.composing;
                                })
                                .on_change(move |val: &str| {
                                    let mut guard = ctrl_chg.borrow_mut();
                                    guard.btw.ensure_session(&scope_chg).item_question_text =
                                        val.to_owned();
                                    guard.bump_btw_structure();
                                })
                                .on_submit(move |_: &str| {
                                    let mut guard = ctrl_sub.borrow_mut();
                                    let composing = guard
                                        .btw
                                        .session_for(&key_sub)
                                        .is_some_and(|s| s.item_input_composing);
                                    if !composing && guard.btw.commit_item_question(&key_sub) {
                                        guard.bump_btw_structure();
                                    }
                                }),
                        )
                        .child(
                            view()
                                .test_id(&format!("btn-btw-ask-save-{idx}"))
                                .h(px(28.))
                                .px(px(8.))
                                .rounded(px(6.))
                                .bg(aside_soft)
                                .cursor_pointer()
                                .hover(move |s| s.bg(hover_bg))
                                .flex()
                                .items_center()
                                .on_press(move || {
                                    let mut guard = ctrl_save.borrow_mut();
                                    if guard.btw.commit_item_question(&key_save) {
                                        guard.bump_btw_structure();
                                    }
                                })
                                .child(text("保存").text_size(font_px).text_color(aside)),
                        ),
                );
            } else if !item_question.trim().is_empty() {
                card = card.child(
                    view()
                        .test_id(&format!("btn-btw-ask-edit-inline-{idx}"))
                        .px(px(8.))
                        .py(px(4.))
                        .rounded(px(6.))
                        .bg(aside_soft)
                        .cursor_pointer()
                        .hover(move |s| s.bg(hover_bg))
                        .on_press(move || {
                            let mut guard = ctrl_inline_edit.borrow_mut();
                            guard.btw.begin_edit_item_question(
                                &scope_inline_edit,
                                inline_edit_id.clone(),
                            );
                            guard.bump_btw_structure();
                        })
                        .child(
                            text(SharedString::from(format!("↳ {}", item_question.trim())))
                                .text_size(font_px)
                                .text_color(aside)
                                .whitespace_normal(),
                        ),
                );
            }

            queue_list = queue_list.child(card);
        }
    }

    let ctrl_resume = Rc::clone(&ctrl);
    let scope_resume = active_scope.clone();

    let ctrl_q_chg = Rc::clone(&ctrl);
    let scope_q_chg = active_scope.clone();
    let ctrl_q_comp = Rc::clone(&ctrl);
    let scope_q_comp = active_scope.clone();
    let ctrl_q_sub = Rc::clone(&ctrl);
    let scope_q_sub = active_scope.clone();
    let cx_q_sub = cx.clone();

    let ctrl_clear = Rc::clone(&ctrl);
    let key_clear = owner_key.clone();

    let ctrl_send = Rc::clone(&ctrl);
    let scope_send = active_scope.clone();
    let cx_send = cx.clone();

    let mut engine_row = view()
        .flex()
        .flex_row()
        .items_center()
        .flex_wrap()
        .gap(px(6.))
        .child(
            text("引擎")
                .text_size(font_px)
                .text_color(theme.text_faint)
                .flex_shrink_0(),
        );

    for kind in [HarnessKind::Codex, HarnessKind::Pi, HarnessKind::Agy] {
        let is_selected = kind == selected_harness;
        let ctrl_eng = Rc::clone(&ctrl);
        let scope_eng = active_scope.clone();
        engine_row = engine_row.child(
            view()
                .test_id(&format!("btn-btw-engine-{}", kind.code()))
                .h(px(30.))
                .px(px(10.))
                .rounded(px(6.))
                .bg(if is_selected { aside_soft } else { theme.bg })
                .border_1()
                .border_color(if is_selected {
                    aside_border
                } else {
                    theme.line
                })
                .cursor_pointer()
                .hover(move |s| s.bg(hover_bg))
                .flex()
                .items_center()
                .on_press(move || {
                    let mut guard = ctrl_eng.borrow_mut();
                    guard.btw.ensure_session(&scope_eng).selected_harness = Some(kind);
                    guard.bump_btw_structure();
                })
                .child(
                    text(kind.label())
                        .text_size(font_px)
                        .font_weight(if is_selected {
                            FontWeight::SEMIBOLD
                        } else {
                            FontWeight::NORMAL
                        })
                        .text_color(if is_selected { aside } else { theme.text_muted }),
                ),
        );
    }

    view()
        .test_id("right-panel-btw-queue-page")
        .flex_1()
        .min_h(px(0.))
        .flex()
        .flex_col()
        .child(
            view()
                .px(px(14.))
                .py(px(10.))
                .border_b_1()
                .border_color(theme.line)
                .flex()
                .flex_col()
                .gap(px(6.))
                .child(
                    view()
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
                                .gap(px(6.))
                                .child(
                                    view()
                                        .px(px(6.))
                                        .py(px(2.))
                                        .rounded(px(5.))
                                        .bg(aside_soft)
                                        .border_1()
                                        .border_color(aside_border)
                                        .child(
                                            text("/btw")
                                                .font_family(theme.fonts.mono_stack.clone())
                                                .text_size(font_px)
                                                .font_weight(FontWeight::SEMIBOLD)
                                                .text_color(aside),
                                        ),
                                )
                                .child(
                                    text(SharedString::from(format!(
                                        "待解释收集队列（{}）",
                                        items.len()
                                    )))
                                    .text_size(font_px)
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(theme.text),
                                ),
                        )
                        .child(
                            view()
                                .px(px(8.))
                                .py(px(2.))
                                .rounded(px(5.))
                                .bg(theme.good.opacity(0.10))
                                .border_1()
                                .border_color(theme.good.opacity(0.28))
                                .child(
                                    text("不污染主会话")
                                        .text_size(font_px)
                                        .text_color(theme.good),
                                ),
                        ),
                )
                .child(
                    text("先收集片段（零请求），点击下方按钮才开启独立只读旁白会话。")
                        .text_size(font_px)
                        .text_color(theme.text_faint)
                        .whitespace_normal(),
                ),
        )
        .when(has_active_session, |col| {
            col.child(
                view()
                    .test_id("btn-btw-resume-session")
                    .mx(px(12.))
                    .mt(px(10.))
                    .px(px(10.))
                    .py(px(8.))
                    .rounded(px(9.))
                    .bg(aside_soft)
                    .border_1()
                    .border_color(aside_border)
                    .cursor_pointer()
                    .hover(move |s| s.bg(aside.opacity(0.20)))
                    .flex()
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .gap(px(8.))
                    .on_press(move || {
                        let mut guard = ctrl_resume.borrow_mut();
                        guard.btw.ensure_session(&scope_resume).mode = BtwPanelMode::Session;
                        guard.bump_btw_structure();
                    })
                    .child(
                        text(if session_streaming {
                            "旁白会话生成中 · 返回查看"
                        } else {
                            "旁白会话进行中 · 返回查看"
                        })
                        .text_size(font_px)
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(theme.text)
                        .truncate(),
                    )
                    .child(
                        text("返回 →")
                            .text_size(font_px)
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(aside)
                            .flex_shrink_0(),
                    ),
            )
        })
        .child(queue_list)
        .child(
            view()
                .flex_shrink_0()
                .px(px(12.))
                .py(px(10.))
                .bg(theme.panel)
                .border_t_1()
                .border_color(theme.line)
                .flex()
                .flex_col()
                .gap(px(8.))
                .child(
                    view()
                        .w_full()
                        .px(px(10.))
                        .py(px(6.))
                        .rounded(px(9.))
                        .bg(theme.bg)
                        .border_1()
                        .border_color(theme.line_strong)
                        .child(
                            input()
                                .test_id("input-btw-queue-question")
                                .w_full()
                                .value(queue_question_value)
                                .placeholder("对以上片段统一提问（可选）…")
                                .placeholder_color(theme.text_faint)
                                .text_size(font_px)
                                .text_color(theme.text)
                                .on_composition_change(move |comp: &Composition| {
                                    let mut guard = ctrl_q_comp.borrow_mut();
                                    guard.btw.ensure_session(&scope_q_comp).queue_input_composing =
                                        comp.composing;
                                })
                                .on_change(move |val: &str| {
                                    let mut guard = ctrl_q_chg.borrow_mut();
                                    guard.btw.ensure_session(&scope_q_chg).queue_question_text =
                                        val.to_owned();
                                    guard.bump_btw_structure();
                                })
                                .on_submit(move |_: &str| {
                                    let plan = {
                                        let mut guard = ctrl_q_sub.borrow_mut();
                                        let composing = guard
                                            .btw
                                            .ensure_session(&scope_q_sub)
                                            .queue_input_composing;
                                        if composing {
                                            None
                                        } else {
                                            let model = cx_q_sub.store.model.borrow();
                                            let p = guard.btw.start_explain(&scope_q_sub, &model);
                                            if p.is_some() {
                                                guard.bump_btw_structure();
                                            }
                                            p
                                        }
                                    };
                                    if let Some(plan) = plan {
                                        dispatch_btw_plan(&cx_q_sub, plan);
                                        show_aux_toast(
                                            &cx_q_sub.store,
                                            ToastTone::Info,
                                            "已基于冻结快照开启独立旁白会话 · 主会话不受影响",
                                        );
                                    }
                                }),
                        ),
                )
                .child(engine_row)
                .child(
                    view()
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(6.))
                        .child(
                            view()
                                .test_id("btn-btw-queue-clear")
                                .h(px(34.))
                                .px(px(12.))
                                .rounded(theme.r_control)
                                .border_1()
                                .border_color(theme.line)
                                .when(!items.is_empty(), |btn| {
                                    btn.cursor_pointer()
                                        .hover(move |s| s.bg(hover_bg))
                                        .on_press(move || {
                                            let mut guard = ctrl_clear.borrow_mut();
                                            if guard.btw.clear_queue(&key_clear) {
                                                guard.bump_btw_structure();
                                            }
                                        })
                                })
                                .when(items.is_empty(), |btn| btn.opacity(0.45))
                                .flex()
                                .items_center()
                                .justify_center()
                                .child(
                                    text("清空")
                                        .text_size(font_px)
                                        .text_color(theme.text_muted),
                                ),
                        )
                        .child(
                            view()
                                .test_id("btn-btw-send-explain")
                                .flex_1()
                                .h(px(34.))
                                .px(px(12.))
                                .rounded(theme.r_control)
                                .bg(if can_send { aside } else { aside.opacity(0.32) })
                                .when(can_send, |btn| {
                                    btn.cursor_pointer()
                                        .hover(move |s| s.bg(aside.opacity(0.88)))
                                        .on_press(move || {
                                            let plan = {
                                                let mut guard = ctrl_send.borrow_mut();
                                                let model = cx_send.store.model.borrow();
                                                let p =
                                                    guard.btw.start_explain(&scope_send, &model);
                                                if p.is_some() {
                                                    guard.bump_btw_structure();
                                                }
                                                p
                                            };
                                            if let Some(plan) = plan {
                                                dispatch_btw_plan(&cx_send, plan);
                                                show_aux_toast(
                                                    &cx_send.store,
                                                    ToastTone::Info,
                                                    "已基于冻结快照开启独立旁白会话 · 主会话不受影响",
                                                );
                                            }
                                        })
                                })
                                .flex()
                                .items_center()
                                .justify_center()
                                .child(
                                    text("发送并打开侧边解释")
                                        .text_size(font_px)
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(dark_ink)
                                        .truncate(),
                                ),
                        ),
                )
                .child(
                    text(SharedString::from(format!(
                        "发送时冻结主会话快照（{main_msg_count} 条消息）· 只读无工具"
                    )))
                    .text_size(font_px)
                    .text_color(theme.text_faint)
                    .whitespace_normal(),
                ),
        )
        .into_element()
}

#[allow(clippy::too_many_arguments)]
fn render_btw_session_stage(
    cx: &FeatureCtx,
    theme: &NshTheme,
    ctrl: Rc<std::cell::RefCell<super::AuxController>>,
    active_scope: BtwOwnerScope,
    owner_key: String,
    fallback_harness: HarnessKind,
    session: Option<BtwSessionState>,
) -> AnyElement {
    let aside = theme.aside_accent();
    let aside_soft = theme.aside_soft();
    let aside_border = theme.aside_border();
    let dark_ink = Hsla::from(rgb(0x18181B));
    let err_sig = theme.signal(SignalPriority::Error);
    let font_px = ui_font_size(theme);
    let hover_bg = theme.hover;

    let Some(sess) = session else {
        return view()
            .test_id("right-panel-btw-session-empty")
            .flex_1()
            .flex()
            .items_center()
            .justify_center()
            .p(px(16.))
            .child(
                text("尚未开启侧边旁白会话")
                    .text_size(font_px)
                    .text_color(theme.text_muted),
            )
            .into_element();
    };

    let harness_label = sess.effective_harness(fallback_harness).label();
    let is_streaming = sess.is_streaming();
    let has_conclusion = sess.latest_assistant_conclusion().is_some();
    let can_send_follow_up = !is_streaming && !sess.follow_up_text.trim().is_empty();
    let switched_away_from_origin = sess.owner.storage_key() != active_scope.storage_key();

    let ctrl_stop = Rc::clone(&ctrl);
    let key_stop = owner_key.clone();
    let cx_stop = cx.clone();

    let ctrl_toggle_ex = Rc::clone(&ctrl);
    let key_toggle_ex = owner_key.clone();

    let mut msg_scroll = scroll()
        .test_id("btw-session-messages-scroll")
        .flex_1()
        .min_h(px(0.))
        .px(px(14.))
        .py(px(12.))
        .flex()
        .flex_col()
        .gap(px(10.));

    for (idx, msg) in sess.messages.iter().enumerate() {
        if msg.role == BtwMessageRole::User {
            msg_scroll = msg_scroll.child(
                view()
                    .key(SharedString::from(msg.id.clone()))
                    .test_id(&format!("btw-msg-u-{idx}"))
                    .w_full()
                    .px(px(10.))
                    .py(px(8.))
                    .rounded(px(10.))
                    .bg(theme.raised)
                    .border_1()
                    .border_color(theme.line)
                    .child(
                        text(SharedString::from(msg.content.clone()))
                            .text_size(font_px)
                            .text_color(theme.text)
                            .whitespace_normal(),
                    ),
            );
        } else {
            let err_opt = msg.error.clone();
            let ctrl_retry = Rc::clone(&ctrl);
            let key_retry = owner_key.clone();
            let cx_retry = cx.clone();

            // P1-15: ONLY the active streaming answer's text body subscribes to `btw_stream_rev`
            // and `store.signals.btw_stream_rev`; completed/historical turns stay static leaf nodes
            // with zero rebuilds per streaming delta.
            let body_el: Option<AnyElement> = if msg.streaming {
                let ctrl_stream = Rc::clone(&ctrl);
                let store_stream = Rc::clone(&cx.store);
                let owner_stream = owner_key.clone();
                let msg_id_stream = msg.id.clone();
                let text_color = theme.text;
                let muted_color = theme.text_muted;
                let bg_color = theme.bg;
                let line_color = theme.line;
                Some(
                    dynamic(move || {
                        let _ = store_stream.signals.btw_stream_rev.get();
                        let local_stream_rev = ctrl_stream.borrow().btw_stream_rev;
                        let _ = local_stream_rev.get();

                        let live_content = ctrl_stream
                            .borrow()
                            .btw
                            .session_for(&owner_stream)
                            .and_then(|s| s.messages.iter().find(|m| m.id == msg_id_stream))
                            .map(|m| (m.content.clone(), m.streaming))
                            .unwrap_or_else(|| (String::new(), true));

                        let is_placeholder = live_content.0.is_empty() && live_content.1;
                        let rendered = if is_placeholder {
                            "正在基于冻结快照生成只读解释…".to_string()
                        } else if live_content.1 {
                            format!("{} ▍", live_content.0)
                        } else {
                            live_content.0
                        };

                        view()
                            .test_id(&format!("btw-msg-a-stream-leaf-{idx}"))
                            .w_full()
                            .px(px(10.))
                            .py(px(8.))
                            .rounded(px(9.))
                            .bg(bg_color)
                            .border_1()
                            .border_color(line_color)
                            .child(
                                text(SharedString::from(rendered))
                                    .text_size(font_px)
                                    .text_color(if is_placeholder {
                                        muted_color
                                    } else {
                                        text_color
                                    })
                                    .whitespace_normal(),
                            )
                            .into_element()
                    })
                    .into_element(),
                )
            } else if !msg.content.is_empty() {
                Some(
                    view()
                        .w_full()
                        .px(px(10.))
                        .py(px(8.))
                        .rounded(px(9.))
                        .bg(theme.bg)
                        .border_1()
                        .border_color(theme.line)
                        .child(
                            text(SharedString::from(msg.content.clone()))
                                .text_size(font_px)
                                .text_color(theme.text)
                                .whitespace_normal(),
                        )
                        .into_element(),
                )
            } else {
                None
            };

            let msg_el = view()
                .key(SharedString::from(msg.id.clone()))
                .test_id(&format!("btw-msg-a-{idx}"))
                .w_full()
                .flex()
                .flex_col()
                .gap(px(6.))
                .child(
                    view()
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(6.))
                        .child(
                            text(SharedString::from(format!("旁白 · {harness_label}")))
                                .text_size(font_px)
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(aside),
                        )
                        .when(msg.streaming, |hdr| {
                            hdr.child(
                                text("生成中…")
                                    .text_size(font_px)
                                    .text_color(theme.text_faint),
                            )
                        }),
                )
                .when_some(body_el, |el, body| el.child(body))
                .when_some(err_opt, |el, err_msg| {
                    el.child(
                        view()
                            .w_full()
                            .px(px(10.))
                            .py(px(8.))
                            .rounded(px(8.))
                            .bg(err_sig.bg)
                            .border_1()
                            .border_color(err_sig.border)
                            .flex()
                            .flex_col()
                            .items_start()
                            .gap(px(6.))
                            .child(
                                text(SharedString::from(err_msg))
                                    .text_size(font_px)
                                    .text_color(err_sig.ink)
                                    .whitespace_normal(),
                            )
                            .when(!is_streaming, |card| {
                                card.child(
                                    view()
                                        .test_id(&format!("btn-btw-retry-{idx}"))
                                        .h(px(30.))
                                        .px(px(10.))
                                        .rounded(theme.r_chip)
                                        .bg(theme.raised)
                                        .border_1()
                                        .border_color(theme.line_strong)
                                        .cursor_pointer()
                                        .hover(move |s| s.bg(hover_bg))
                                        .flex()
                                        .items_center()
                                        .on_press(move || {
                                            let plan = {
                                                let mut guard = ctrl_retry.borrow_mut();
                                                let model = cx_retry.store.model.borrow();
                                                let p = guard.btw.retry_explain(&key_retry, &model);
                                                if p.is_some() {
                                                    guard.bump_btw_structure();
                                                }
                                                p
                                            };
                                            if let Some(plan) = plan {
                                                dispatch_btw_plan(&cx_retry, plan);
                                            }
                                        })
                                        .child(
                                            text("重试解释")
                                                .text_size(font_px)
                                                .text_color(theme.text),
                                        ),
                                )
                            }),
                    )
                });

            msg_scroll = msg_scroll.child(msg_el);
        }
    }

    let ctrl_f_chg = Rc::clone(&ctrl);
    let key_f_chg = owner_key.clone();
    let ctrl_f_comp = Rc::clone(&ctrl);
    let key_f_comp = owner_key.clone();
    let ctrl_f_sub = Rc::clone(&ctrl);
    let key_f_sub = owner_key.clone();
    let cx_f_sub = cx.clone();

    let ctrl_f_btn = Rc::clone(&ctrl);
    let key_f_btn = owner_key.clone();
    let cx_f_btn = cx.clone();

    let ctrl_cite = Rc::clone(&ctrl);
    let key_cite = owner_key.clone();
    let cx_cite = cx.clone();

    let ctrl_insert = Rc::clone(&ctrl);
    let key_insert = owner_key.clone();
    let cx_insert = cx.clone();

    let ctrl_ret = Rc::clone(&ctrl);
    let key_ret = owner_key.clone();

    let ctrl_close = Rc::clone(&ctrl);
    let key_close = owner_key.clone();
    let cx_close = cx.clone();

    view()
        .test_id("right-panel-btw-session-page")
        .flex_1()
        .min_h(px(0.))
        .flex()
        .flex_col()
        .child(
            view()
                .px(px(12.))
                .py(px(10.))
                .border_b_1()
                .border_color(theme.line)
                .flex()
                .flex_col()
                .gap(px(8.))
                .child(
                    view()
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
                                .gap(px(6.))
                                .min_w(px(0.))
                                .child(
                                    view()
                                        .px(px(6.))
                                        .py(px(2.))
                                        .rounded(px(5.))
                                        .bg(aside_soft)
                                        .border_1()
                                        .border_color(aside_border)
                                        .child(
                                            text("/btw")
                                                .font_family(theme.fonts.mono_stack.clone())
                                                .text_size(font_px)
                                                .font_weight(FontWeight::SEMIBOLD)
                                                .text_color(aside),
                                        ),
                                )
                                .child(
                                    text(SharedString::from(format!("旁白解释 · {harness_label}")))
                                        .text_size(font_px)
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(theme.text)
                                        .truncate(),
                                ),
                        )
                        .when(is_streaming, |row| {
                            row.child(
                                view()
                                    .test_id("btn-btw-stop-stream")
                                    .h(px(30.))
                                    .px(px(10.))
                                    .rounded(theme.r_chip)
                                    .bg(err_sig.bg)
                                    .border_1()
                                    .border_color(err_sig.border)
                                    .cursor_pointer()
                                    .hover(move |s| s.bg(hover_bg))
                                    .flex()
                                    .items_center()
                                    .on_press(move || {
                                        let cancelled = {
                                            let mut guard = ctrl_stop.borrow_mut();
                                            let id = guard.btw.stop_explain(&key_stop);
                                            if id.is_some() {
                                                guard.bump_btw_structure();
                                            }
                                            id
                                        };
                                        if let Some(req_id) = cancelled {
                                            cx_stop.dispatch(UiIntent::DispatchCore(Box::new(
                                                UiCommand::CancelBtwSideExplain {
                                                    request_id: req_id,
                                                },
                                            )));
                                        }
                                    })
                                    .child(
                                        text("停止")
                                            .text_size(font_px)
                                            .font_weight(FontWeight::MEDIUM)
                                            .text_color(err_sig.ink),
                                    ),
                            )
                        }),
                )
                .child(
                    view()
                        .flex()
                        .flex_row()
                        .flex_wrap()
                        .items_center()
                        .gap(px(6.))
                        .child(render_btw_badge(theme, "独立会话", true))
                        .child(render_btw_badge(
                            theme,
                            &format!("快照 @ 第 {} 条", sess.snapshot_item_count),
                            false,
                        ))
                        .child(render_btw_badge(theme, "只读无工具", false))
                        .child(render_btw_badge(theme, "不写入主历史", false)),
                )
                .when(switched_away_from_origin, |hdr| {
                    hdr.child(
                        view()
                            .test_id("btw-origin-target-banner")
                            .px(px(8.))
                            .py(px(5.))
                            .rounded(px(6.))
                            .bg(aside_soft)
                            .border_1()
                            .border_color(aside_border)
                            .child(
                                text(SharedString::from(format!(
                                    "归属原会话：{} · 回插仅写入原会话草稿",
                                    sess.owner.display_label
                                )))
                                .text_size(font_px)
                                .text_color(aside)
                                .whitespace_normal(),
                            ),
                    )
                }),
        )
        .when(!sess.collected_snapshot.is_empty(), |col| {
            let count = sess.collected_snapshot.len();
            let collapsed = sess.excerpts_collapsed;
            col.child(
                view()
                    .mx(px(12.))
                    .mt(px(8.))
                    .rounded(px(9.))
                    .bg(theme.bg)
                    .border_1()
                    .border_color(theme.line_strong)
                    .overflow_hidden()
                    .flex()
                    .flex_col()
                    .child(
                        view()
                            .test_id("btn-btw-toggle-excerpts")
                            .px(px(10.))
                            .py(px(7.))
                            .cursor_pointer()
                            .hover(move |s| s.bg(hover_bg))
                            .flex()
                            .flex_row()
                            .items_center()
                            .justify_between()
                            .gap(px(6.))
                            .on_press(move || {
                                let mut guard = ctrl_toggle_ex.borrow_mut();
                                if let Some(s) = guard.btw.session_for_mut(&key_toggle_ex) {
                                    s.excerpts_collapsed = !s.excerpts_collapsed;
                                    guard.bump_btw_structure();
                                }
                            })
                            .child(
                                text(SharedString::from(format!("已收集片段（{count} 条）")))
                                    .text_size(font_px)
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(theme.text_muted),
                            )
                            .child(
                                text(if collapsed {
                                    "展开 ▾"
                                } else {
                                    "收起 ▴"
                                })
                                .text_size(font_px)
                                .text_color(theme.text_faint),
                            ),
                    )
                    .when(!collapsed, |box_el| {
                        box_el.child(
                            view()
                                .px(px(10.))
                                .pb(px(8.))
                                .flex()
                                .flex_col()
                                .gap(px(6.))
                                .children(sess.collected_snapshot.iter().enumerate().map(
                                    |(idx, item)| {
                                        let preview = truncate_utf8_ellipsis(item.quote.trim(), 96);
                                        let q = item.question.trim().to_string();
                                        view()
                                            .pl(px(8.))
                                            .border_l(px(2.))
                                            .border_l_color(aside_border)
                                            .flex()
                                            .flex_col()
                                            .gap(px(3.))
                                            .child(
                                                text(SharedString::from(format!(
                                                    "{}. {preview}",
                                                    idx + 1
                                                )))
                                                .text_size(font_px)
                                                .text_color(theme.text_muted)
                                                .whitespace_normal(),
                                            )
                                            .when(!q.is_empty(), |row| {
                                                row.child(
                                                    text(SharedString::from(format!("↳ {q}")))
                                                        .text_size(font_px)
                                                        .text_color(aside)
                                                        .whitespace_normal(),
                                                )
                                            })
                                    },
                                )),
                        )
                    }),
            )
        })
        .child(msg_scroll)
        .child(
            view()
                .flex_shrink_0()
                .px(px(12.))
                .py(px(10.))
                .bg(theme.panel)
                .border_t_1()
                .border_color(theme.line)
                .flex()
                .flex_col()
                .gap(px(8.))
                .child(
                    view()
                        .w_full()
                        .px(px(8.))
                        .py(px(6.))
                        .rounded(px(9.))
                        .bg(theme.bg)
                        .border_1()
                        .border_color(theme.line_strong)
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(6.))
                        .child(
                            input()
                                .test_id("input-btw-follow-up")
                                .flex_1()
                                .min_w(px(0.))
                                .value(sess.follow_up_text.clone())
                                .placeholder("在旁白里继续追问…")
                                .placeholder_color(theme.text_faint)
                                .text_size(font_px)
                                .text_color(theme.text)
                                .on_composition_change(move |comp: &Composition| {
                                    let mut guard = ctrl_f_comp.borrow_mut();
                                    if let Some(s) = guard.btw.session_for_mut(&key_f_comp) {
                                        s.follow_up_composing = comp.composing;
                                    }
                                })
                                .on_change(move |val: &str| {
                                    let mut guard = ctrl_f_chg.borrow_mut();
                                    if let Some(s) = guard.btw.session_for_mut(&key_f_chg) {
                                        s.follow_up_text = val.to_owned();
                                        guard.bump_btw_structure();
                                    }
                                })
                                .on_submit(move |_: &str| {
                                    let plan = {
                                        let mut guard = ctrl_f_sub.borrow_mut();
                                        let composing = guard
                                            .btw
                                            .session_for(&key_f_sub)
                                            .is_some_and(|s| s.follow_up_composing);
                                        if composing {
                                            None
                                        } else {
                                            let model = cx_f_sub.store.model.borrow();
                                            let p = guard.btw.submit_follow_up(&key_f_sub, &model);
                                            if p.is_some() {
                                                guard.bump_btw_structure();
                                            }
                                            p
                                        }
                                    };
                                    if let Some(plan) = plan {
                                        dispatch_btw_plan(&cx_f_sub, plan);
                                    }
                                }),
                        )
                        .child(
                            view()
                                .test_id("btn-btw-follow-up-send")
                                .h(px(32.))
                                .px(px(12.))
                                .rounded(px(7.))
                                .bg(if can_send_follow_up {
                                    aside
                                } else {
                                    aside.opacity(0.32)
                                })
                                .when(can_send_follow_up, |btn| {
                                    btn.cursor_pointer()
                                        .hover(move |s| s.bg(aside.opacity(0.88)))
                                        .on_press(move || {
                                            let plan = {
                                                let mut guard = ctrl_f_btn.borrow_mut();
                                                let model = cx_f_btn.store.model.borrow();
                                                let p =
                                                    guard.btw.submit_follow_up(&key_f_btn, &model);
                                                if p.is_some() {
                                                    guard.bump_btw_structure();
                                                }
                                                p
                                            };
                                            if let Some(plan) = plan {
                                                dispatch_btw_plan(&cx_f_btn, plan);
                                            }
                                        })
                                })
                                .flex()
                                .items_center()
                                .justify_center()
                                .flex_shrink_0()
                                .child(
                                    text("发送")
                                        .text_size(font_px)
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(dark_ink),
                                ),
                        ),
                )
                .child(
                    view()
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(6.))
                        .child(
                            view()
                                .test_id("btn-btw-cite-to-main")
                                .flex_1()
                                .h(px(34.))
                                .px(px(10.))
                                .rounded(theme.r_control)
                                .bg(if has_conclusion { aside_soft } else { theme.bg })
                                .border_1()
                                .border_color(if has_conclusion {
                                    aside_border
                                } else {
                                    theme.line
                                })
                                .when(has_conclusion, |btn| {
                                    btn.cursor_pointer()
                                        .hover(move |s| s.bg(aside.opacity(0.22)))
                                        .on_press(move || {
                                            let intent = ctrl_cite
                                                .borrow_mut()
                                                .btw
                                                .build_cite_conclusion_intent(&key_cite);
                                            if let Some(intent) = intent {
                                                cx_cite.dispatch(intent);
                                                show_aux_toast(
                                                    &cx_cite.store,
                                                    ToastTone::Success,
                                                    "已将旁白结论作为引用加入原会话输入框",
                                                );
                                            } else {
                                                show_aux_toast(
                                                    &cx_cite.store,
                                                    ToastTone::Info,
                                                    "暂无可引用的旁白结论",
                                                );
                                            }
                                        })
                                })
                                .when(!has_conclusion, |btn| btn.opacity(0.45))
                                .flex()
                                .items_center()
                                .justify_center()
                                .child(
                                    text("引用回主会话")
                                        .text_size(font_px)
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(if has_conclusion {
                                            aside
                                        } else {
                                            theme.text_muted
                                        })
                                        .truncate(),
                                ),
                        )
                        .child(
                            view()
                                .test_id("btn-btw-insert-text-to-main")
                                .h(px(34.))
                                .px(px(10.))
                                .rounded(theme.r_control)
                                .bg(theme.bg)
                                .border_1()
                                .border_color(theme.line)
                                .when(has_conclusion, |btn| {
                                    btn.cursor_pointer()
                                        .hover(move |s| s.bg(hover_bg))
                                        .on_press(move || {
                                            let intent = {
                                                let guard = ctrl_insert.borrow();
                                                let model = cx_insert.store.model.borrow();
                                                guard.btw.build_insert_conclusion_text_intent(
                                                    &key_insert,
                                                    &model,
                                                )
                                            };
                                            if let Some(intent) = intent {
                                                cx_insert.dispatch(intent);
                                                show_aux_toast(
                                                    &cx_insert.store,
                                                    ToastTone::Success,
                                                    "已将旁白结论正文插入原会话输入框",
                                                );
                                            }
                                        })
                                })
                                .when(!has_conclusion, |btn| btn.opacity(0.45))
                                .flex()
                                .items_center()
                                .justify_center()
                                .child(
                                    text("插入正文")
                                        .text_size(font_px)
                                        .text_color(theme.text_muted),
                                ),
                        ),
                )
                .child(
                    view()
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(6.))
                        .child(
                            view()
                                .test_id("btn-btw-return-queue")
                                .flex_1()
                                .h(px(32.))
                                .px(px(10.))
                                .rounded(theme.r_control)
                                .border_1()
                                .border_color(theme.line)
                                .cursor_pointer()
                                .hover(move |s| s.bg(hover_bg))
                                .flex()
                                .items_center()
                                .justify_center()
                                .on_press(move || {
                                    let mut guard = ctrl_ret.borrow_mut();
                                    if let Some(s) = guard.btw.session_for_mut(&key_ret) {
                                        s.mode = BtwPanelMode::Queue;
                                        guard.bump_btw_structure();
                                    }
                                })
                                .child(
                                    text("返回收集列表")
                                        .text_size(font_px)
                                        .text_color(theme.text_muted),
                                ),
                        )
                        .child(
                            view()
                                .test_id("btn-btw-close-clear")
                                .flex_1()
                                .h(px(32.))
                                .px(px(10.))
                                .rounded(theme.r_control)
                                .border_1()
                                .border_color(theme.line)
                                .cursor_pointer()
                                .hover(move |s| s.bg(hover_bg))
                                .flex()
                                .items_center()
                                .justify_center()
                                .on_press(move || {
                                    let cancelled = {
                                        let mut guard = ctrl_close.borrow_mut();
                                        let c = guard.btw.close_and_clear(&key_close);
                                        guard.bump_btw_structure();
                                        c
                                    };
                                    if let Some(req_id) = cancelled {
                                        cx_close.dispatch(UiIntent::DispatchCore(Box::new(
                                            UiCommand::CancelBtwSideExplain { request_id: req_id },
                                        )));
                                    }
                                    show_aux_toast(
                                        &cx_close.store,
                                        ToastTone::Info,
                                        "已关闭旁白会话并清空收集队列",
                                    );
                                })
                                .child(
                                    text("关闭并清空")
                                        .text_size(font_px)
                                        .text_color(theme.text_muted),
                                ),
                        ),
                ),
        )
        .into_element()
}

fn render_btw_badge(theme: &NshTheme, label: &str, emphasize: bool) -> AnyElement {
    let aside = theme.aside_accent();
    let aside_soft = theme.aside_soft();
    let aside_border = theme.aside_border();
    let font_px = ui_font_size(theme);
    view()
        .px(px(8.))
        .py(px(2.))
        .rounded(px(5.))
        .bg(if emphasize { aside_soft } else { theme.bg })
        .border_1()
        .border_color(if emphasize { aside_border } else { theme.line })
        .child(
            text(SharedString::from(label.to_owned()))
                .text_size(font_px)
                .text_color(if emphasize { aside } else { theme.text_muted }),
        )
        .into_element()
}
