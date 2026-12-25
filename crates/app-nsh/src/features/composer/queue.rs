//! Follow-up message queue manager & per-event transition dequeue engine (`WO-208`, `R2 §四`, `Prep-A`).
//!
//! Invariants:
//! - `install(cx)` intercepts `UiIntent::{QueueDraft, SteerDraft, SteerOrQueue}` and returns `true`
//!   so `bridge/dispatch.rs` NEVER falls back to unqueued direct submission.
//! - Each queued item preserves a unique monotonic `queue_id` and a complete immutable snapshot of
//!   the original [`SendDraftPayload`], stamped with `DraftSubmitSource::Queued { queue_item_id }`
//!   so late receipts (`__queued__:<id>:<draft_key>`) NEVER clear newer edits in the live composer.
//! - Auto-dequeue consumes `ui.drain_thread_transitions()` per event (NEVER relying on the
//!   single-slot `last_thread_transition`): when thread A finishes normally, B is running, and
//!   C was manually stopped in the same batch, ONLY A auto-dequeues.
//! - Every dequeue routes through [`super::preflight::submit_with_preflight`] so queued drafts
//!   carrying annotations are verified identically to direct sends.

use std::collections::{BTreeMap, BTreeSet, HashMap, VecDeque};

use workbench_core::model::{PeerConnectionStatus, ThinkingLevel, ThreadRunState, WorkbenchStore};

use crate::bridge::dispatch::handle_intent;
use crate::contracts::{DraftMutation, DraftSubmitSource, DraftTarget, SendDraftPayload, UiIntent};
use crate::store::{DirtyFlags, ThreadTransitionRecord, UiStore};
use crate::theme::{TOAST_DEFAULT_DURATION, ToastTone};

use super::preflight::{
    ComposerSubmitDecision, submit_with_preflight, submit_with_preflight_auto_dequeue,
};
use super::slash::ConfirmedSlashCommand;
use super::state::ComposerRuntime;

/// Canonical owner key for a thread queue (`remote::<host>::<tid>` or local `<tid>`).
pub fn queue_owner_key(host_id: Option<&str>, thread_id: &str) -> String {
    match host_id.map(str::trim).filter(|h| !h.is_empty()) {
        Some(host) => format!("remote::{host}::{}", thread_id.trim()),
        None => thread_id.trim().to_owned(),
    }
}

/// One immutable queued follow-up message awaiting turn completion.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QueuedDraftItem {
    pub queue_id: u64,
    pub owner_key: String,
    pub host_id: Option<String>,
    pub thread_id: String,
    /// Complete immutable snapshot of the original draft payload at enqueue time.
    pub payload: SendDraftPayload,
    /// Pre-composition raw body text captured when a confirmed `/` command chip was active (`P1-03`).
    pub raw_body_text: Option<String>,
    /// Confirmed `/` command chip captured at enqueue time so editing restores it faithfully (`P1-03`).
    pub confirmed_slash: Option<ConfirmedSlashCommand>,
    /// Scoped model override captured at enqueue time (`P1-03`).
    pub model_override: Option<String>,
    /// Scoped thinking override captured at enqueue time (`P1-03`).
    pub thinking_override: Option<ThinkingLevel>,
    /// Concise single-line preview displayed inside the dock queue drawer.
    pub summary: String,
}

impl QueuedDraftItem {
    pub fn image_count(&self) -> usize {
        self.payload.images.len()
    }

    pub fn reference_count(&self) -> usize {
        self.payload.references.len()
    }

    pub fn annotation_count(&self) -> usize {
        self.payload.annotations.len()
    }

    pub fn file_count(&self) -> usize {
        self.payload.files.len()
    }
}

/// Pure, per-thread FIFO queue store owned by `WO-208`.
#[derive(Debug, Default)]
pub struct ComposerQueueManager {
    next_queue_id: u64,
    queues: BTreeMap<String, VecDeque<QueuedDraftItem>>,
    /// Threads paused from auto-dequeue after explicit user stop (`was_user_stop == true`).
    paused_owners: BTreeSet<String>,
    /// Threads whose embedded queue drawer is manually collapsed by the user.
    collapsed_drawers: BTreeSet<String>,
}

impl ComposerQueueManager {
    /// Enqueues an immutable snapshot for `(host_id, thread_id)` and returns its assigned `queue_id`.
    pub fn enqueue(&mut self, payload: SendDraftPayload) -> Option<QueuedDraftItem> {
        self.enqueue_with_meta(payload, None, None, None, None)
    }

    /// Enqueues an immutable snapshot preserving optional confirmed `/` chip, pre-composed raw
    /// body text, and scoped config overrides for lossless edit restoration (`WO-209b`, `P1-03`).
    pub fn enqueue_with_meta(
        &mut self,
        mut payload: SendDraftPayload,
        raw_body_text: Option<String>,
        confirmed_slash: Option<ConfirmedSlashCommand>,
        model_override: Option<String>,
        thinking_override: Option<ThinkingLevel>,
    ) -> Option<QueuedDraftItem> {
        let thread_id = payload
            .thread_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())?
            .to_owned();
        let owner_key = queue_owner_key(payload.remote_host_id.as_deref(), &thread_id);
        self.next_queue_id = self.next_queue_id.saturating_add(1);
        let queue_id = self.next_queue_id;
        payload.submit_source = DraftSubmitSource::Queued {
            queue_item_id: format!("q-{queue_id}"),
        };
        let summary = build_queue_summary(&payload);
        let item = QueuedDraftItem {
            queue_id,
            owner_key: owner_key.clone(),
            host_id: payload.remote_host_id.clone(),
            thread_id,
            payload,
            raw_body_text,
            confirmed_slash,
            model_override,
            thinking_override,
            summary,
        };
        // Ordinary enqueue strictly preserves any existing user-stop pause on `owner_key`
        // (`WO-209d`, `R3-P1-01`). Only explicit resume / immediate-send / send-all or a
        // parent-accepted explicit new turn clears `paused_owners`.
        self.queues
            .entry(owner_key)
            .or_default()
            .push_back(item.clone());
        Some(item)
    }

    pub fn items_for(&self, owner_key: &str) -> Vec<QueuedDraftItem> {
        self.queues
            .get(owner_key)
            .map(|q| q.iter().cloned().collect())
            .unwrap_or_default()
    }

    /// Looks up one queued item by `(owner_key, queue_id)` without mutating queue order (`P1-3`).
    pub fn find_item(&self, owner_key: &str, queue_id: u64) -> Option<&QueuedDraftItem> {
        self.queues
            .get(owner_key)?
            .iter()
            .find(|item| item.queue_id == queue_id)
    }

    pub fn len_for(&self, owner_key: &str) -> usize {
        self.queues.get(owner_key).map_or(0, VecDeque::len)
    }

    pub fn is_paused(&self, owner_key: &str) -> bool {
        self.paused_owners.contains(owner_key)
    }

    pub fn pause_owner(&mut self, owner_key: &str) {
        self.paused_owners.insert(owner_key.to_owned());
    }

    pub fn resume_owner(&mut self, owner_key: &str) {
        self.paused_owners.remove(owner_key);
    }

    pub fn is_drawer_expanded(&self, owner_key: &str) -> bool {
        !self.collapsed_drawers.contains(owner_key)
    }

    pub fn toggle_drawer(&mut self, owner_key: &str) -> bool {
        if self.collapsed_drawers.remove(owner_key) {
            true
        } else {
            self.collapsed_drawers.insert(owner_key.to_owned());
            false
        }
    }

    /// Removes and returns a specific queued item by `queue_id`.
    pub fn remove_item(&mut self, owner_key: &str, queue_id: u64) -> Option<QueuedDraftItem> {
        let queue = self.queues.get_mut(owner_key)?;
        let pos = queue.iter().position(|item| item.queue_id == queue_id)?;
        let removed = queue.remove(pos);
        if queue.is_empty() {
            self.queues.remove(owner_key);
        }
        removed
    }

    /// Looks up the FIFO head item for `owner_key` without removing it (`WO-209b`, `P1-05`).
    pub fn peek_front(&self, owner_key: &str) -> Option<&QueuedDraftItem> {
        self.queues.get(owner_key)?.front()
    }

    /// Pops the FIFO head item for `owner_key`.
    pub fn pop_front(&mut self, owner_key: &str) -> Option<QueuedDraftItem> {
        let queue = self.queues.get_mut(owner_key)?;
        let item = queue.pop_front();
        if queue.is_empty() {
            self.queues.remove(owner_key);
        }
        item
    }

    /// Re-inserts a popped item back at the front when preflight blocks or awaits async verification.
    pub fn push_front(&mut self, item: QueuedDraftItem) {
        let owner_key = item.owner_key.clone();
        self.queues.entry(owner_key).or_default().push_front(item);
    }

    /// Clears all queued items for a removed or archived thread.
    pub fn clear_owner(&mut self, owner_key: &str) {
        self.queues.remove(owner_key);
        self.paused_owners.remove(owner_key);
        self.collapsed_drawers.remove(owner_key);
    }

    /// Clears all queued items belonging to a removed/revoked remote host.
    pub fn clear_remote_host(&mut self, host_id: &str) {
        let prefix = format!("remote::{}::", host_id.trim());
        self.queues.retain(|k, _| !k.starts_with(&prefix));
        self.paused_owners.retain(|k| !k.starts_with(&prefix));
        self.collapsed_drawers.retain(|k| !k.starts_with(&prefix));
    }

    /// Evaluates one per-event [`ThreadTransitionRecord`] and decides whether that owner is
    /// eligible for automatic FIFO dequeue (`Prep-A`, `R2 §四`, `WO-209b P1-02`).
    ///
    /// Rules:
    /// - If `record.was_user_stop`: pauses auto-dequeue for that owner and returns `None`.
    /// - Only a genuine `prev_running == true -> ThreadRunState::Completed && !was_user_stop`
    ///   transition (strictly excluding failed `Idle`, `NeedsAttention`, and `Running`) for a
    ///   non-paused owner with queued items returns `Some(owner_key)`.
    pub fn evaluate_transition(&mut self, record: &ThreadTransitionRecord) -> Option<String> {
        let owner_key = queue_owner_key(record.host_id.as_deref(), &record.thread_id);
        if record.was_user_stop {
            self.pause_owner(&owner_key);
            return None;
        }
        if !record.prev_running || !matches!(record.next_state, ThreadRunState::Completed) {
            return None;
        }
        if self.paused_owners.contains(&owner_key) {
            return None;
        }
        if self.len_for(&owner_key) == 0 {
            return None;
        }
        Some(owner_key)
    }
}

/// Builds a concise single-line preview label for a queued draft payload.
pub fn build_queue_summary(payload: &SendDraftPayload) -> String {
    let first_line = payload
        .content
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .unwrap_or("");
    if !first_line.is_empty() {
        let mut chars = first_line.chars();
        let short: String = chars.by_ref().take(64).collect();
        return if chars.next().is_some() {
            format!("{short}…")
        } else {
            short
        };
    }
    let mut parts = Vec::new();
    if !payload.annotations.is_empty() {
        parts.push(format!("{} 条批注", payload.annotations.len()));
    }
    if !payload.images.is_empty() {
        parts.push(format!("{} 张图片", payload.images.len()));
    }
    if !payload.files.is_empty() {
        parts.push(format!("{} 个文件", payload.files.len()));
    }
    if !payload.references.is_empty() {
        parts.push(format!("{} 个引用", payload.references.len()));
    }
    if parts.is_empty() {
        "排队消息".to_owned()
    } else {
        parts.join(" · ")
    }
}

/// Enqueues `payload` into WO-208's per-thread FIFO queue (capturing any active confirmed `/`
/// chip, pre-composed raw body text, and scoped config overrides for lossless edit restoration)
/// and clears the live composer draft ONLY if its version still matches `payload.draft_version`.
pub fn enqueue_draft_for_composer(
    ui: &UiStore,
    runtime: &ComposerRuntime,
    payload: SendDraftPayload,
) -> Option<QueuedDraftItem> {
    if *ui.shutdown_closing.borrow() {
        return None;
    }
    let draft_key = payload.draft_key.clone();
    let target = DraftTarget::from_target_owner(Some(&draft_key));
    let expected_version = payload.draft_version;
    let (live_raw_text, thread_model, thread_thinking) = {
        let model = ui.model.borrow();
        let owner_ref = (!draft_key.is_empty()).then_some(draft_key.as_str());
        let raw = model.draft_for(owner_ref).to_owned();
        let (tm, tt) = if let Some(ref host_id) = payload.remote_host_id {
            model
                .active_remote_thread
                .as_ref()
                .filter(|r| {
                    r.host_id == *host_id
                        && payload.thread_id.as_deref() == Some(r.summary.thread_id.as_str())
                })
                .map(|r| (r.summary.model_id.clone(), r.summary.thinking_level))
                .unwrap_or((None, None))
        } else {
            payload
                .thread_id
                .as_deref()
                .and_then(|tid| model.threads.iter().find(|t| t.id == tid))
                .map(|t| (t.model_id.clone(), t.thinking_level))
                .unwrap_or((None, None))
        };
        (raw, tm, tt)
    };

    let item = {
        let mut st = runtime.state.borrow_mut();
        let confirmed_slash = st.confirmed_slash_by_draft.get(&draft_key).cloned();
        let raw_body_text = confirmed_slash.as_ref().map(|_| live_raw_text);
        let model_override = st
            .draft_model_overrides
            .get(&draft_key)
            .cloned()
            .or_else(|| {
                payload
                    .model_id
                    .clone()
                    .filter(|m| Some(m.as_str()) != thread_model.as_deref())
            });
        let thinking_override = st
            .draft_thinking_overrides
            .get(&draft_key)
            .copied()
            .or_else(|| {
                payload
                    .thinking_level
                    .filter(|t| Some(*t) != thread_thinking)
            });
        let enqueued = st.queue.enqueue_with_meta(
            payload,
            raw_body_text,
            confirmed_slash,
            model_override,
            thinking_override,
        )?;
        st.confirmed_slash_by_draft.remove(&draft_key);
        st.clear_draft_config_overrides(&draft_key);
        enqueued
    };
    // Clear live draft strictly via single-writer `MutateDraft::ClearIfVersionMatches`.
    handle_intent(
        ui,
        UiIntent::MutateDraft {
            target_owner: target.into_target_owner(),
            expected_version: Some(expected_version),
            mutation: DraftMutation::ClearIfVersionMatches { expected_version },
        },
    );
    runtime.bump_queue();
    runtime.bump_local();
    Some(item)
}

/// Handles `UiIntent::SteerDraft` / `UiIntent::SteerOrQueue` inside `208`'s registered intent
/// handler, returning `true` so `bridge/dispatch.rs` never takes the unqueued fallback path.
pub fn handle_steer_or_queue_intent(
    ui: &UiStore,
    runtime: &ComposerRuntime,
    payload: SendDraftPayload,
    force_steer: bool,
) -> bool {
    if *ui.shutdown_closing.borrow() {
        return true;
    }
    let is_running = is_payload_target_running(ui, &payload);
    if force_steer {
        let mut steer_payload = payload;
        if matches!(steer_payload.submit_source, DraftSubmitSource::Direct) {
            steer_payload.submit_source = DraftSubmitSource::Steer;
        }
        let _ = submit_with_preflight(ui, runtime, steer_payload, None);
        return true;
    }
    if is_running
        && payload
            .thread_id
            .as_deref()
            .is_some_and(|t| !t.trim().is_empty())
    {
        let _ = enqueue_draft_for_composer(ui, runtime, payload);
        return true;
    }
    let _ = submit_with_preflight(ui, runtime, payload, None);
    true
}

/// Explicitly resumes a user-paused queue owner (`WO-209c`, `R2-P1-02`).
pub fn resume_queue_for_owner(runtime: &ComposerRuntime, owner_key: &str) -> bool {
    let resumed = {
        let mut st = runtime.state.borrow_mut();
        let was_paused = st.queue.is_paused(owner_key);
        st.queue.resume_owner(owner_key);
        was_paused
    };
    if resumed {
        runtime.bump_queue();
        runtime.bump_local();
    }
    resumed
}

/// Immediately sends a specific queued item via the unified preflight pipeline (e.g. "立即发送"
/// / Steer button on a queued row).
///
/// P1-05: NEVER pops the item prior to dispatch! The item is removed by `preflight` ONLY when
/// parent-layer handoff (`Accepted | QueuedBackpressure`) is confirmed; on rejection, disconnect,
/// shutdown, or pending preflight, the item remains untouched at its exact original queue position.
pub fn dispatch_queued_item_now(
    ui: &UiStore,
    runtime: &ComposerRuntime,
    owner_key: &str,
    queue_id: u64,
) -> Option<ComposerSubmitDecision> {
    let item = {
        let mut st = runtime.state.borrow_mut();
        let item = st.queue.find_item(owner_key, queue_id)?.clone();
        // Explicit user "立即发" resumes auto-dequeue pause for this owner (`WO-209c`, `R2-P1-02`).
        st.queue.resume_owner(owner_key);
        st.stop_pending_threads.remove(owner_key);
        item
    };
    let decision = submit_with_preflight(ui, runtime, item.payload, Some(item.queue_id));
    runtime.bump_queue();
    Some(decision)
}

/// Removes a queued item and cancels any in-flight async preflight snapshot & context bound to it (`P1-3`, `P1-01`).
pub fn remove_queued_item_for_composer(
    ui: &UiStore,
    runtime: &ComposerRuntime,
    owner_key: &str,
    queue_id: u64,
) -> Option<QueuedDraftItem> {
    let (removed, removed_reqs) = {
        let mut st = runtime.state.borrow_mut();
        let removed = st.queue.remove_item(owner_key, queue_id);
        let removed_reqs = st.remove_pending_preflight_for_queue_item(queue_id);
        (removed, removed_reqs)
    };
    if !removed_reqs.is_empty() {
        super::preflight::cleanup_removed_preflight_contexts(ui, runtime, &removed_reqs);
    }
    if removed.is_some() {
        runtime.bump_queue();
        runtime.bump_local();
    }
    removed
}

/// Immediately sends/steers ALL queued items for `owner_key` in FIFO order (`WO-134`, `P1-5`,
/// `WO-209b P1-05`).
///
/// Peeks without premature removal; stops immediately on the first non-`Dispatched` item (e.g.
/// parent rejection, disconnect, or pending preflight) so the failed item and all remaining items
/// remain intact in exact FIFO order.
pub fn dispatch_all_queued_for_owner(
    ui: &UiStore,
    runtime: &ComposerRuntime,
    owner_key: &str,
) -> Vec<(u64, ComposerSubmitDecision)> {
    let mut results = Vec::new();
    if *ui.shutdown_closing.borrow() {
        return results;
    }
    {
        // Explicit user "发送全部" resumes auto-dequeue pause for this owner (`WO-209c`, `R2-P1-02`).
        let mut st = runtime.state.borrow_mut();
        st.queue.resume_owner(owner_key);
        st.stop_pending_threads.remove(owner_key);
    }
    loop {
        let next = runtime.state.borrow().queue.peek_front(owner_key).cloned();
        let Some(item) = next else {
            break;
        };
        let qid = item.queue_id;
        let decision = submit_with_preflight(ui, runtime, item.payload, Some(qid));
        let dispatched = matches!(decision, ComposerSubmitDecision::Dispatched);
        results.push((qid, decision));
        if !dispatched {
            break;
        }
        // Defensive guard against infinite loop if an external handler left the item in queue.
        if runtime
            .state
            .borrow()
            .queue
            .find_item(owner_key, qid)
            .is_some()
        {
            break;
        }
    }
    if !results.is_empty() {
        runtime.bump_queue();
    }
    results
}

/// Restores a queued item back into the live composer draft for editing (`WO-209b`, `P1-03`).
///
/// Invariants:
/// - Rejects cleanly (preserving BOTH queued item `X` at its original position and active draft `Y`
///   field-for-field) whenever the active draft already holds ANY non-empty text, IME composition
///   state/text, confirmed `/` command, scoped config override, reference, annotation, image, or file.
/// - Verifies the active composer target still owns `(owner_key, item.payload.draft_key)`.
/// - Writes text and all attachments using explicit `expected_version: Some(current_version)` and
///   verifies `last_draft_mutation.applied == true` after every step BEFORE removing `X` from queue.
pub fn edit_queued_item_in_composer(
    ui: &UiStore,
    runtime: &ComposerRuntime,
    owner_key: &str,
    queue_id: u64,
) -> bool {
    edit_queued_item_in_composer_with_expected_version(ui, runtime, owner_key, queue_id, None)
}

/// Same as [`edit_queued_item_in_composer`] with an optional explicit `expected_version` override
/// for deterministic version-conflict testing (`WO-209b`, `P1-03`).
pub fn edit_queued_item_in_composer_with_expected_version(
    ui: &UiStore,
    runtime: &ComposerRuntime,
    owner_key: &str,
    queue_id: u64,
    explicit_expected_version: Option<u64>,
) -> bool {
    if *ui.shutdown_closing.borrow() {
        return false;
    }

    let Some(item) = runtime
        .state
        .borrow()
        .queue
        .find_item(owner_key, queue_id)
        .cloned()
    else {
        return false;
    };

    // 1. Verify active composer target matches `(owner_key, item.payload.draft_key)`.
    let (active_draft_key, active_owner_key, live_draft) = {
        let model = ui.model.borrow();
        let owner_opt = model.active_composer_draft_key();
        let dk = owner_opt.clone().unwrap_or_default();
        let ok = active_queue_owner_key(&model);
        let draft = model.draft_payload_for(owner_opt.as_deref());
        (dk, ok, draft)
    };
    if active_draft_key != item.payload.draft_key || active_owner_key != owner_key {
        show_queue_warning(ui, runtime, "当前会话已切换，已保留排队消息原件");
        return false;
    }

    // 2. Lossless conflict guard: if the active draft has ANY text, IME composition, confirmed
    //    slash command, config override, or attachment/reference/annotation, preserve BOTH `X` and `Y`.
    let has_conflict = {
        let st = runtime.state.borrow();
        !live_draft.text.is_empty()
            || st.composing
            || !st.composing_text.is_empty()
            || st
                .confirmed_slash_by_draft
                .contains_key(&live_draft.draft_key)
            || st.draft_model_overrides.contains_key(&live_draft.draft_key)
            || st
                .draft_thinking_overrides
                .contains_key(&live_draft.draft_key)
            || !live_draft.references.is_empty()
            || !live_draft.annotations.is_empty()
            || !live_draft.images.is_empty()
            || !live_draft.files.is_empty()
    };
    if has_conflict {
        show_queue_warning(
            ui,
            runtime,
            "当前输入框已有草稿、输入法组合内容、指令或附件，请先发送或清空后再编辑排队消息",
        );
        return false;
    }

    // 3. Version-checked restoration via `MutateDraft`; verify every receipt before removing `X`.
    let target = DraftTarget::from_target_owner(Some(&item.payload.draft_key));
    let target_owner = target.into_target_owner();
    let expected_draft_key = item.payload.draft_key.clone();
    let restore_text = item
        .raw_body_text
        .clone()
        .unwrap_or_else(|| item.payload.content.clone());

    let mut cur_version = explicit_expected_version.unwrap_or(live_draft.version);
    let mut mutated_live_draft = false;

    let mut mutations: Vec<DraftMutation> = Vec::with_capacity(
        1 + item.payload.references.len()
            + item.payload.annotations.len()
            + item.payload.images.len()
            + item.payload.files.len(),
    );
    mutations.push(DraftMutation::SetText(restore_text.clone()));
    for reference in &item.payload.references {
        mutations.push(DraftMutation::AttachReference(reference.clone()));
    }
    for ann in &item.payload.annotations {
        mutations.push(DraftMutation::UpsertAnnotation(ann.clone()));
    }
    for img in &item.payload.images {
        mutations.push(DraftMutation::AttachImage(img.clone()));
    }
    for file in &item.payload.files {
        mutations.push(DraftMutation::AttachFile(file.clone()));
    }

    for mutation in mutations {
        ui.transient.borrow_mut().last_draft_mutation = None;
        handle_intent(
            ui,
            UiIntent::MutateDraft {
                target_owner: target_owner.clone(),
                expected_version: Some(cur_version),
                mutation,
            },
        );
        let receipt = ui.transient.borrow().last_draft_mutation.clone();
        let Some(applied_receipt) = receipt
            .filter(|r| r.draft_key == expected_draft_key && r.applied && r.version >= cur_version)
        else {
            if mutated_live_draft {
                handle_intent(
                    ui,
                    UiIntent::MutateDraft {
                        target_owner: target_owner.clone(),
                        expected_version: Some(cur_version),
                        mutation: DraftMutation::ClearIfVersionMatches {
                            expected_version: cur_version,
                        },
                    },
                );
            }
            show_queue_warning(
                ui,
                runtime,
                "恢复排队消息到草稿失败（草稿版本冲突或会话已变化），已完整保留原排队消息",
            );
            return false;
        };
        if applied_receipt.version > cur_version {
            mutated_live_draft = true;
        }
        cur_version = applied_receipt.version;
    }

    // 4. Re-verify active target and version did not drift before removing `X` from queue.
    let still_matches = {
        let model = ui.model.borrow();
        let owner_opt = model.active_composer_draft_key();
        owner_opt.as_deref().unwrap_or_default() == expected_draft_key
            && active_queue_owner_key(&model) == owner_key
            && model.draft_version_for(owner_opt.as_deref()) == cur_version
    };
    if !still_matches {
        if mutated_live_draft {
            handle_intent(
                ui,
                UiIntent::MutateDraft {
                    target_owner,
                    expected_version: Some(cur_version),
                    mutation: DraftMutation::ClearIfVersionMatches {
                        expected_version: cur_version,
                    },
                },
            );
        }
        show_queue_warning(ui, runtime, "会话状态已变更，已完整保留原排队消息");
        return false;
    }

    // 5. Restoration confirmed: remove `X` (and clear any stale preflight snapshot bound to `X`)
    //    and restore its confirmed slash command + scoped config overrides.
    if remove_queued_item_for_composer(ui, runtime, owner_key, queue_id).is_none() {
        return false;
    }
    {
        let mut st = runtime.state.borrow_mut();
        if let Some(cmd) = item.confirmed_slash {
            st.confirmed_slash_by_draft
                .insert(expected_draft_key.clone(), cmd);
        }
        if let Some(model_id) = item.model_override {
            st.draft_model_overrides
                .insert(expected_draft_key.clone(), model_id);
        }
        if let Some(thinking) = item.thinking_override {
            st.draft_thinking_overrides
                .insert(expected_draft_key.clone(), thinking);
        }
        st.last_observed_draft_text
            .insert(expected_draft_key, restore_text);
        st.local_notice = None;
    }
    runtime.bump_queue();
    runtime.bump_local();
    true
}

#[derive(Debug, Default)]
struct OwnerBatchSettlement {
    settled_completed: bool,
    saw_user_stop: bool,
}

/// Drains ALL queued per-event [`ThreadTransitionRecord`] items from `ui.drain_thread_transitions()`,
/// aggregates the ENTIRE batch per target owner, and re-verifies authoritative `store.model` +
/// pause/disconnect state before auto-dequeuing AT MOST ONE item per eligible owner
/// (`Prep-A`, `R2 §四`, `WO-209b P1-02`).
///
/// Returns the list of `(owner_key, queue_id, decision)` processed during this drain pass.
pub fn process_pending_thread_transitions(
    ui: &UiStore,
    runtime: &ComposerRuntime,
) -> Vec<(String, u64, ComposerSubmitDecision)> {
    let transitions = ui.drain_thread_transitions();
    if transitions.is_empty() || *ui.shutdown_closing.borrow() {
        return Vec::new();
    }

    // 1. Aggregate EVERY transition record in the batch per owner_key so a later `Running`,
    //    `NeedsAttention`, `Idle` (failure), or user stop in the same batch ALWAYS revokes an
    //    earlier `Completed` transition for the same target!
    let mut owner_order: Vec<String> = Vec::new();
    let mut settlements: HashMap<String, OwnerBatchSettlement> = HashMap::new();
    let mut stopped_preflight_ids: Vec<u64> = Vec::new();
    {
        let mut st = runtime.state.borrow_mut();
        for rec in &transitions {
            let owner_key = queue_owner_key(rec.host_id.as_deref(), &rec.thread_id);
            if !settlements.contains_key(&owner_key) {
                owner_order.push(owner_key.clone());
            }
            let entry = settlements.entry(owner_key.clone()).or_default();
            if rec.was_user_stop {
                st.queue.pause_owner(&owner_key);
                stopped_preflight_ids
                    .extend(st.remove_pending_preflight_for_queue_owner(&owner_key));
                entry.saw_user_stop = true;
                entry.settled_completed = false;
            } else {
                match &rec.next_state {
                    ThreadRunState::Completed => {
                        if rec.prev_running && !entry.saw_user_stop {
                            entry.settled_completed = true;
                        }
                    }
                    ThreadRunState::Running { .. }
                    | ThreadRunState::NeedsAttention
                    | ThreadRunState::Idle => {
                        entry.settled_completed = false;
                    }
                }
            }
        }
    }

    if !stopped_preflight_ids.is_empty() {
        super::preflight::cleanup_removed_preflight_contexts(ui, runtime, &stopped_preflight_ids);
    }

    let eligible_owners: Vec<String> = owner_order
        .into_iter()
        .filter(|owner| {
            settlements
                .get(owner)
                .is_some_and(|s| s.settled_completed && !s.saw_user_stop)
        })
        .collect();

    // 2. Re-read authoritative `store.model` and pause/disconnect flags immediately before sending
    //    at most ONE queued item per still-eligible owner (without premature removal, `P1-05`).
    let mut dispatched = Vec::new();
    for owner_key in eligible_owners {
        if !can_auto_dequeue_owner(ui, runtime, &owner_key) {
            continue;
        }
        let Some(item) = runtime.state.borrow().queue.peek_front(&owner_key).cloned() else {
            continue;
        };
        let queue_id = item.queue_id;
        let decision = submit_with_preflight_auto_dequeue(ui, runtime, item.payload, queue_id);
        dispatched.push((owner_key, queue_id, decision));
    }

    if !dispatched.is_empty() {
        runtime.bump_queue();
    }
    dispatched
}

/// Authoritative pre-dequeue eligibility check re-reading live `UiStore::model`, pause flags,
/// `stop_pending_threads`, and transport/disconnect state (`WO-209b P1-02`, `WO-209c R2-P1-02`).
pub(crate) fn can_auto_dequeue_owner(
    ui: &UiStore,
    runtime: &ComposerRuntime,
    owner_key: &str,
) -> bool {
    if *ui.shutdown_closing.borrow() || *ui.transport_disconnected.borrow() {
        return false;
    }
    {
        let st = runtime.state.borrow();
        if st.queue.is_paused(owner_key)
            || st.stop_pending_threads.contains(owner_key)
            || st.queue.len_for(owner_key) == 0
        {
            return false;
        }
    }

    let model = ui.model.borrow();
    if let Some(rest) = owner_key.strip_prefix("remote::")
        && let Some((host_id, tid)) = rest.split_once("::")
    {
        // Peer must not be revoked or removed.
        if model
            .paired_peers
            .iter()
            .any(|p| p.host_id == host_id && p.revoked)
        {
            return false;
        }
        if ui.paired_peers_authoritative.get()
            && !model.paired_peers.iter().any(|p| p.host_id == host_id)
        {
            return false;
        }

        let host_state = model.remote_host_states.get(host_id);
        if let Some(hs) = host_state {
            if matches!(
                hs.status,
                PeerConnectionStatus::Offline
                    | PeerConnectionStatus::Revoked
                    | PeerConnectionStatus::Reconnecting
            ) {
                return false;
            }
            if hs.pending_interactions.iter().any(|pi| pi.thread_id == tid) {
                return false;
            }
        }

        let active_match = model
            .active_remote_thread
            .as_ref()
            .filter(|r| r.host_id == host_id && r.summary.thread_id == tid);
        let summary_match =
            host_state.and_then(|hs| hs.threads.iter().find(|t| t.thread_id == tid));

        // Unknown / unloaded background remote thread state MUST conservatively keep queue!
        if active_match.is_none() && summary_match.is_none() {
            return false;
        }
        // Background (non-active) remote thread requires an explicitly Online host state.
        if active_match.is_none()
            && !host_state.is_some_and(|hs| hs.status == PeerConnectionStatus::Online)
        {
            return false;
        }
        if let Some(r) = active_match {
            if !matches!(r.summary.state, ThreadRunState::Completed)
                || !matches!(r.thread.state, ThreadRunState::Completed)
                || !r.thread.pending_interactions.is_empty()
                || r.summary.pending_interaction_count > 0
            {
                return false;
            }
        }
        if let Some(ts) = summary_match {
            if !matches!(ts.state, ThreadRunState::Completed) || ts.pending_interaction_count > 0 {
                return false;
            }
        }
        return true;
    }

    // Local thread: must exist, not archived, strictly `Completed`, zero pending interactions,
    // not stopped, and zero active disconnect/pending-verification banners.
    if model
        .archived_threads
        .iter()
        .any(|a| a.thread.id == owner_key)
        || model
            .viewing_archived_thread
            .as_ref()
            .is_some_and(|a| a.id == owner_key)
    {
        return false;
    }
    let Some(thread) = model.threads.iter().find(|t| t.id == owner_key) else {
        return false;
    };
    matches!(thread.state, ThreadRunState::Completed)
        && thread.pending_interactions.is_empty()
        && !model.stopped_thread_ids.contains(owner_key)
        && model.disconnect_banner_for(owner_key).is_none()
}

fn active_queue_owner_key(model: &WorkbenchStore) -> String {
    if let Some(ref r) = model.active_remote_thread {
        queue_owner_key(Some(&r.host_id), &r.summary.thread_id)
    } else if let Some(ref tid) = model.active_thread_id {
        queue_owner_key(None, tid)
    } else {
        String::new()
    }
}

fn show_queue_warning(ui: &UiStore, runtime: &ComposerRuntime, msg: &str) {
    let owned = msg.to_owned();
    let id = ui
        .toast
        .borrow_mut()
        .show(ToastTone::Warning, owned.clone());
    ui.signals.toast_action.set(None);
    ui.schedule_toast_expiry(id, TOAST_DEFAULT_DURATION);
    let mut dirty = DirtyFlags::default();
    dirty.toast = true;
    ui.commit_dirty(&dirty);
    runtime.state.borrow_mut().local_notice = Some((true, owned));
    runtime.bump_local();
}

fn is_payload_target_running(ui: &UiStore, payload: &SendDraftPayload) -> bool {
    let model = ui.model.borrow();
    if let Some(ref host_id) = payload.remote_host_id {
        return model.active_remote_thread.as_ref().is_some_and(|r| {
            r.host_id == *host_id
                && payload.thread_id.as_deref() == Some(r.summary.thread_id.as_str())
                && r.summary.state.is_running()
        });
    }
    payload.thread_id.as_deref().is_some_and(|tid| {
        model
            .threads
            .iter()
            .find(|t| t.id == tid)
            .is_some_and(|t| t.state.is_running())
    })
}
