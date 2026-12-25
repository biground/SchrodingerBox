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

use std::collections::{BTreeMap, BTreeSet, VecDeque};

use crate::bridge::dispatch::handle_intent;
use crate::contracts::{DraftMutation, DraftSubmitSource, DraftTarget, SendDraftPayload, UiIntent};
use crate::store::{ThreadTransitionRecord, UiStore};

use super::preflight::{ComposerSubmitDecision, submit_with_preflight};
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
    pub fn enqueue(&mut self, mut payload: SendDraftPayload) -> Option<QueuedDraftItem> {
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
            summary,
        };
        // Explicit new enqueue clears any previous user-stop pause on that owner.
        self.paused_owners.remove(&owner_key);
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
    /// eligible for automatic FIFO dequeue (`Prep-A`, `R2 §四`).
    ///
    /// Rules:
    /// - If `record.was_user_stop`: pauses auto-dequeue for that owner and returns `false`.
    /// - If `record.next_state.is_running()` or `!record.prev_running`: returns `false`.
    /// - Only a genuine `prev_running == true -> !next_state.is_running() && !was_user_stop`
    ///   transition for a non-paused owner with queued items returns `true`.
    pub fn evaluate_transition(&mut self, record: &ThreadTransitionRecord) -> Option<String> {
        let owner_key = queue_owner_key(record.host_id.as_deref(), &record.thread_id);
        if record.was_user_stop {
            self.pause_owner(&owner_key);
            return None;
        }
        if !record.prev_running || record.next_state.is_running() {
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

/// Enqueues `payload` into WO-208's per-thread FIFO queue and clears the live composer draft ONLY
/// if its version still matches `payload.draft_version` (never clobbering newer edits).
pub fn enqueue_draft_for_composer(
    ui: &UiStore,
    runtime: &ComposerRuntime,
    payload: SendDraftPayload,
) -> Option<QueuedDraftItem> {
    if *ui.shutdown_closing.borrow() {
        return None;
    }
    let target = DraftTarget::from_target_owner(Some(&payload.draft_key));
    let expected_version = payload.draft_version;
    let item = runtime.state.borrow_mut().queue.enqueue(payload)?;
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

/// Immediately sends a specific queued item via the unified preflight pipeline (e.g. "立即发送"
/// / Steer button on a queued row). If preflight blocks or awaits async verification, the item is
/// retained safely at the head of the queue.
pub fn dispatch_queued_item_now(
    ui: &UiStore,
    runtime: &ComposerRuntime,
    owner_key: &str,
    queue_id: u64,
) -> Option<ComposerSubmitDecision> {
    let item = runtime
        .state
        .borrow_mut()
        .queue
        .remove_item(owner_key, queue_id)?;
    let decision = submit_with_preflight(ui, runtime, item.payload.clone(), Some(item.queue_id));
    if !matches!(decision, ComposerSubmitDecision::Dispatched) {
        runtime.state.borrow_mut().queue.push_front(item);
    }
    runtime.bump_queue();
    Some(decision)
}

/// Removes a queued item and cancels any in-flight async preflight snapshot bound to it (`P1-3`).
pub fn remove_queued_item_for_composer(
    ui: &UiStore,
    runtime: &ComposerRuntime,
    owner_key: &str,
    queue_id: u64,
) -> Option<QueuedDraftItem> {
    let (removed, cleared_pending) = {
        let mut st = runtime.state.borrow_mut();
        let removed = st.queue.remove_item(owner_key, queue_id);
        let cleared_pending = if st
            .pending_preflight_submit
            .as_ref()
            .is_some_and(|p| p.source_queue_id == Some(queue_id))
        {
            st.pending_preflight_submit = None;
            true
        } else {
            false
        };
        (removed, cleared_pending)
    };
    if cleared_pending {
        let _ = ui.clear_pending_preflight_review();
    }
    if removed.is_some() {
        runtime.bump_queue();
        runtime.bump_local();
    }
    removed
}

/// Immediately sends/steers ALL queued items for `owner_key` in FIFO order (`WO-134`, `P1-5`).
/// Stops on the first item whose preflight returns non-`Dispatched` and preserves remaining FIFO items.
pub fn dispatch_all_queued_for_owner(
    ui: &UiStore,
    runtime: &ComposerRuntime,
    owner_key: &str,
) -> Vec<(u64, ComposerSubmitDecision)> {
    let mut results = Vec::new();
    if *ui.shutdown_closing.borrow() {
        return results;
    }
    loop {
        let next = runtime.state.borrow_mut().queue.pop_front(owner_key);
        let Some(item) = next else {
            break;
        };
        let qid = item.queue_id;
        let decision = submit_with_preflight(ui, runtime, item.payload.clone(), Some(qid));
        let dispatched = matches!(decision, ComposerSubmitDecision::Dispatched);
        if !dispatched {
            runtime.state.borrow_mut().queue.push_front(item);
            results.push((qid, decision));
            break;
        }
        results.push((qid, decision));
    }
    if !results.is_empty() {
        runtime.bump_queue();
    }
    results
}

/// Pops a queued item back into the live composer draft for editing (`MutateDraft` single writer),
/// also cancelling any pending async preflight snapshot referencing that `queue_id` (`P1-3`).
pub fn edit_queued_item_in_composer(
    ui: &UiStore,
    runtime: &ComposerRuntime,
    owner_key: &str,
    queue_id: u64,
) -> bool {
    let Some(item) = remove_queued_item_for_composer(ui, runtime, owner_key, queue_id) else {
        return false;
    };
    let target = DraftTarget::from_target_owner(Some(&item.payload.draft_key));
    let target_owner = target.into_target_owner();
    handle_intent(
        ui,
        UiIntent::MutateDraft {
            target_owner: target_owner.clone(),
            expected_version: None,
            mutation: DraftMutation::SetText(item.payload.content),
        },
    );
    for reference in item.payload.references {
        handle_intent(
            ui,
            UiIntent::MutateDraft {
                target_owner: target_owner.clone(),
                expected_version: None,
                mutation: DraftMutation::AttachReference(reference),
            },
        );
    }
    for ann in item.payload.annotations {
        handle_intent(
            ui,
            UiIntent::MutateDraft {
                target_owner: target_owner.clone(),
                expected_version: None,
                mutation: DraftMutation::UpsertAnnotation(ann),
            },
        );
    }
    for img in item.payload.images {
        handle_intent(
            ui,
            UiIntent::MutateDraft {
                target_owner: target_owner.clone(),
                expected_version: None,
                mutation: DraftMutation::AttachImage(img),
            },
        );
    }
    for file in item.payload.files {
        handle_intent(
            ui,
            UiIntent::MutateDraft {
                target_owner: target_owner.clone(),
                expected_version: None,
                mutation: DraftMutation::AttachFile(file),
            },
        );
    }
    runtime.bump_queue();
    runtime.bump_local();
    true
}

/// Drains ALL queued per-event [`ThreadTransitionRecord`] items from `ui.drain_thread_transitions()`
/// and auto-dequeues strictly the owners whose turn finished naturally without a manual stop
/// (`Prep-A`, `R2 §四`).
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

    let mut eligible_owners: Vec<String> = Vec::new();
    {
        let mut st = runtime.state.borrow_mut();
        for rec in &transitions {
            if let Some(owner_key) = st.queue.evaluate_transition(rec)
                && !eligible_owners.contains(&owner_key)
            {
                eligible_owners.push(owner_key);
            }
        }
    }

    let mut dispatched = Vec::new();
    for owner_key in eligible_owners {
        // Do not auto-dequeue if the target thread currently has pending interactions or is running.
        if has_blocking_pending_interaction(ui, &owner_key) {
            continue;
        }
        let Some(item) = runtime.state.borrow_mut().queue.pop_front(&owner_key) else {
            continue;
        };
        let queue_id = item.queue_id;
        let decision =
            submit_with_preflight(ui, runtime, item.payload.clone(), Some(item.queue_id));
        if !matches!(decision, ComposerSubmitDecision::Dispatched) {
            runtime.state.borrow_mut().queue.push_front(item);
        }
        dispatched.push((owner_key, queue_id, decision));
    }

    if !dispatched.is_empty() {
        runtime.bump_queue();
    }
    dispatched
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

fn has_blocking_pending_interaction(ui: &UiStore, owner_key: &str) -> bool {
    let model = ui.model.borrow();
    if let Some(rest) = owner_key.strip_prefix("remote::")
        && let Some((host_id, tid)) = rest.split_once("::")
    {
        return model.active_remote_thread.as_ref().is_some_and(|r| {
            r.host_id == host_id
                && r.summary.thread_id == tid
                && !r.thread.pending_interactions.is_empty()
        });
    }
    model
        .threads
        .iter()
        .find(|t| t.id == owner_key)
        .is_some_and(|t| !t.pending_interactions.is_empty())
}
