//! Isolated per-`UiStore` runtime state for WO-208 (`features/composer/**`).
//!
//! Keeps all composer-local UI and coordination state scoped to a specific `UiStore` instance
//! (keyed by pointer with `Weak<UiStore>` liveness cleanup) so multiple headless tests or
//! windows never leak state across stores, and no parent files need modification.

use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::rc::{Rc, Weak};
use std::time::Instant;

use nsh_core::prelude::*;
use workbench_core::model::{DraftAnnotation, HarnessKind, ThinkingLevel};

use crate::contracts::{
    GhostPresentKey, GhostPresentReceipt, GhostPresentTracker, SendDraftPayload,
};
use crate::store::UiStore;

use super::mention::MentionOverlayState;
use super::popovers::ComposerPopoverKind;
use super::prediction::{ComposerPredictions, GhostPlan, PendingGhostPresentFrame};
use super::queue::{ComposerQueueManager, queue_owner_key};
use super::slash::{ConfirmedSlashCommand, SlashOverlayState, SlashTemplateModalState};

/// Composite pending-preflight slot key isolating live drafts and queued items across owners (`P1-01`).
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct PendingPreflightKey {
    pub draft_key: String,
    pub source_queue_id: Option<u64>,
}

impl PendingPreflightKey {
    pub fn new(draft_key: impl Into<String>, source_queue_id: Option<u64>) -> Self {
        Self {
            draft_key: draft_key.into(),
            source_queue_id,
        }
    }
}

/// Snapshot of a pending submission waiting for async preflight revalidation (`210`/`211`).
///
/// Stores the COMPLETE immutable original payload and identity (`owner`, `draft_key`,
/// `draft_version`, `request_id`, `annotations`, attachments, and queue origin) so revalidation
/// NEVER reconstructs or guesses the payload from mutable live state (`Prep-B`, `R4 §4`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PendingSubmitSnapshot {
    pub request_id: u64,
    /// Original composer draft owner (`None` = explicit local blank new-thread draft `""`).
    pub owner: Option<String>,
    pub draft_key: String,
    pub draft_version: u64,
    pub annotations: Vec<DraftAnnotation>,
    /// Complete immutable submission payload captured when the user or queue triggered submit.
    pub payload: SendDraftPayload,
    /// Queue item ID when this submission originated from queue auto-dequeue or manual steer.
    pub source_queue_id: Option<u64>,
    /// True when this submission originated from automatic turn-completion dequeue (`WO-209c`, `R2-P1-02`).
    pub from_auto_dequeue: bool,
    /// Ensures a single `PreflightRevalidateNotice` triggers at most one revalidation attempt.
    pub revalidated_once: bool,
}

/// Immutable content fingerprint of an annotation locked by `StaleLocked` (`P2-1`).
///
/// Rebinding the same annotation ID (mutating `target_item_id`, `source_start`, `source_end`, or
/// `quote`) changes its fingerprint and automatically unlocks it without requiring deletion.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StaleAnnotationFingerprint {
    pub target_item_id: String,
    pub source_start: usize,
    pub source_end: usize,
    pub quote: String,
}

impl StaleAnnotationFingerprint {
    pub fn from_annotation(ann: &DraftAnnotation) -> Self {
        Self {
            target_item_id: ann.target_item_id.clone(),
            source_start: ann.source_start,
            source_end: ann.source_end,
            quote: ann.quote.clone(),
        }
    }
}

/// Active latched stale-annotation barrier keyed by draft owner (`Prep-B`, `P2-1`).
///
/// Once `StaleLocked` is reported for one or more annotations, sending remains blocked until the
/// user explicitly rebinds (changing the anchor/quote fingerprint) or removes every locked ID.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct StaleLockLatch {
    pub locked_annotations: BTreeMap<String, Option<StaleAnnotationFingerprint>>,
    pub reason: String,
}

/// Tracked mounted `<Input>` handle and generation so `ShellFocusRegion::Composer` F6 focus
/// immediately invalidates on unmount without stale focus calls.
#[derive(Clone, Default)]
pub struct ComposerFocusHandle {
    pub generation: u64,
    pub input_ref: Option<ElementRef>,
}

/// Scoped pending dangerous permission confirmation (`WO-209b`, `P0-01`).
///
/// Captures `(thread_id, workspace_id, draft_key, draft_generation, harness, mode_id)` so a
/// delayed confirm click after switching workspaces, threads, remote drafts, or harnesses is
/// immediately invalidated and rejected.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PendingDangerousPermission {
    pub thread_id: Option<String>,
    pub workspace_id: String,
    pub draft_key: String,
    pub draft_generation: u64,
    pub harness: HarnessKind,
    pub mode_id: String,
}

/// Committed authoritative composer target identity used to separate real target switches
/// from late/background `CoreEvent` replies (`WO-209c`, `R2-P1-01`, `R2-P1-03`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AuthoritativeComposerTarget {
    pub active_thread: crate::store::ActiveThreadSignal,
    pub draft_key: String,
    pub workspace_id: String,
    pub is_remote_new_draft: bool,
}

/// Captures the current committed authoritative composer target from [`UiStore::model`].
///
/// For existing local/remote threads (`!active_thread.is_empty_state()`), the active target is
/// uniquely identified by `(active_thread, draft_key)`; `workspace_id` is scoped strictly to
/// new-thread drafts so same-thread refreshes never falsely report a target switch when
/// `model.active_workspace_id` synchronizes with the thread's workspace metadata.
pub fn snapshot_authoritative_composer_target(ui: &UiStore) -> AuthoritativeComposerTarget {
    let model = ui.model.borrow();
    let active_thread = if let Some(remote) = model.active_remote_thread.as_ref() {
        crate::store::ActiveThreadSignal::remote(
            remote.host_id.clone(),
            remote.summary.thread_id.clone(),
        )
    } else if let Some(tid) = model.active_thread_id.as_ref() {
        crate::store::ActiveThreadSignal::local(tid.clone())
    } else {
        crate::store::ActiveThreadSignal::default()
    };
    let draft_key = model.active_composer_draft_key().unwrap_or_default();
    let workspace_id = if active_thread.is_empty_state() {
        model.active_workspace_id.clone()
    } else {
        String::new()
    };
    let is_remote_new_draft = model.remote_new_thread_draft.is_some();
    AuthoritativeComposerTarget {
        active_thread,
        draft_key,
        workspace_id,
        is_remote_new_draft,
    }
}

/// Mutable interior state of one composer runtime bound to a single [`UiStore`].
pub struct ComposerState {
    /// Active text input focus flag (mirrored with `store.overlays.composer_focused`).
    pub focused: bool,
    /// Active IME composition flag (mirrored with `store.overlays.is_composing`).
    pub composing: bool,
    /// Active IME preedit text currently being composed (`WO-209b`, `P1-03`).
    pub composing_text: String,
    /// Current UTF-16 selection reported by native `Input::on_selection_change`.
    pub selection: Selection,
    /// Last caret bounds in the input's border-box coordinates (`on_caret_move`).
    pub caret_bounds: Bounds<Points>,
    /// Last measured or estimated content clip bounds inside the composer editor host.
    pub editor_clip_bounds: Bounds<Points>,
    /// Monotonic layout revision bumped whenever caret, viewport, scroll, blur, occlusion,
    /// or window identity changes (`Prep-E`).
    pub layout_rev: u64,
    /// Monotonic frame counter for ghost presentation receipts.
    pub next_ghost_frame_id: u64,
    /// Multiline ghost-text prediction cache (per-owner isolated).
    pub predictions: ComposerPredictions,
    /// Authoritative presentation guard ensuring Tab NEVER accepts unpresented/stale ghosts.
    pub ghost_tracker: GhostPresentTracker,
    /// Currently computed visual ghost layout plan for the active draft.
    pub active_ghost_plan: Option<GhostPlan>,
    /// Pending presentation frame capturing `invalidation_generation` at submit time (`Prep-E`).
    pub pending_ghost_frame: Option<PendingGhostPresentFrame>,
    /// Locally invalidated ghost key after Tab accept to prevent double-insert before `on_change`.
    pub consumed_ghost_key: Option<GhostPresentKey>,
    /// Per-thread FIFO follow-up message queue with per-event transition dequeue.
    pub queue: ComposerQueueManager,
    /// Concurrent immutable pending submissions awaiting `PreflightRevalidateNotice` (`210`/`211`),
    /// indexed by `request_id` so multiple owners and live/queued drafts never overwrite each other (`P1-01`).
    pub pending_preflight_submits: BTreeMap<u64, PendingSubmitSnapshot>,
    /// Latched stale-annotation locks keyed by `draft_key`.
    pub stale_locks: BTreeMap<String, StaleLockLatch>,
    /// Active `/` overlay state.
    pub slash_overlay: SlashOverlayState,
    /// Confirmed `/` chip attached to the current draft owner (keyed by `draft_key`).
    pub confirmed_slash_by_draft: BTreeMap<String, ConfirmedSlashCommand>,
    /// Prompt template manager modal state (`/` -> 管理模板).
    pub slash_template_modal: SlashTemplateModalState,
    /// Active `@` mention overlay state.
    pub mention_overlay: MentionOverlayState,
    /// Mutually exclusive open composer popover (`Plus`/`Harness`/`Model`/`Thinking`/`Permission`/`Usage`).
    pub open_popover: Option<ComposerPopoverKind>,
    /// Last popover close timestamp for anti-reopen debounce when clicking the same trigger.
    pub last_popover_close_at: Option<(ComposerPopoverKind, Instant)>,
    /// Per-thread expanded state for the collapsible execution plan bar above the dock.
    pub expanded_plans: BTreeSet<String>,
    /// Collapsed state for the annotation shelf inside the composer tray.
    pub annotation_shelf_collapsed: bool,
    /// Whether the user is hovering a valid `DraggedThreadRef` over the dock / empty dropzone.
    pub drag_over_thread_ref: bool,
    /// Whether the user is hovering external OS files over the composer.
    pub drag_over_files: bool,
    /// Per-thread turn start instant for live stopwatch timer in the dock cap.
    pub running_started_at: HashMap<String, Instant>,
    /// Threads currently waiting for `StopTurn` / `StopRemoteThread` completion.
    pub stop_pending_threads: BTreeSet<String>,
    /// Pending dangerous permission confirmation modal (e.g. `--dangerously-skip-permissions`
    /// or Codex Full Access), strictly scoped to `(workspace_id, draft_key, draft_generation)`.
    pub pending_dangerous_permission: Option<PendingDangerousPermission>,
    /// Mounted native `<Input>` handle for F6 focus & atomic `insert_text`.
    pub focus_handle: ComposerFocusHandle,
    /// Optional local feedback banner inside the composer (cleared on edit or next send).
    pub local_notice: Option<(bool, String)>,
    /// Monotonic local revision counter mirrored into reactive signals when mounted.
    pub local_version: u64,
    /// Optional explicit window ID override (defaults to `"workbench"`).
    pub window_id: String,
    /// Scoped per-draft model overrides keyed by `draft_key` (`P1-2`, cleared on switch/submit).
    pub draft_model_overrides: BTreeMap<String, String>,
    /// Scoped per-draft thinking overrides keyed by `draft_key` (`P1-2`, cleared on switch/submit).
    pub draft_thinking_overrides: BTreeMap<String, ThinkingLevel>,
    /// Last draft text seen in `on_change` per `draft_key` to derive accurate post-edit caret
    /// offsets before NSH's subsequent `SelectionChange` arrives (`P1-1`).
    pub last_observed_draft_text: BTreeMap<String, String>,
    /// Last committed authoritative composer target observed by lifecycle hooks (`WO-209c`, `R2-P1-03`).
    pub last_authoritative_target: Option<AuthoritativeComposerTarget>,
    /// Last observed `UiStore::local_new_draft_generation()` (`WO-209c`, `R2-P1-01`, `R2-P2-02`).
    pub last_observed_draft_generation: u64,
    /// Ensures the reactive target/generation cleanup effect is registered at most once per store.
    pub authoritative_target_effect_installed: bool,
}

impl Default for ComposerState {
    fn default() -> Self {
        Self {
            focused: false,
            composing: false,
            composing_text: String::new(),
            selection: Selection::default(),
            caret_bounds: Bounds {
                origin: point(px(0.), px(0.)),
                size: size(px(2.), px(22.)),
            },
            editor_clip_bounds: Bounds {
                origin: point(px(0.), px(0.)),
                size: size(px(640.), px(120.)),
            },
            layout_rev: 1,
            next_ghost_frame_id: 0,
            predictions: ComposerPredictions::default(),
            ghost_tracker: GhostPresentTracker::new("workbench"),
            active_ghost_plan: None,
            pending_ghost_frame: None,
            consumed_ghost_key: None,
            queue: ComposerQueueManager::default(),
            pending_preflight_submits: BTreeMap::new(),
            stale_locks: BTreeMap::new(),
            slash_overlay: SlashOverlayState::default(),
            confirmed_slash_by_draft: BTreeMap::new(),
            slash_template_modal: SlashTemplateModalState::default(),
            mention_overlay: MentionOverlayState::default(),
            open_popover: None,
            last_popover_close_at: None,
            expanded_plans: BTreeSet::new(),
            annotation_shelf_collapsed: false,
            drag_over_thread_ref: false,
            drag_over_files: false,
            running_started_at: HashMap::new(),
            stop_pending_threads: BTreeSet::new(),
            pending_dangerous_permission: None,
            focus_handle: ComposerFocusHandle::default(),
            local_notice: None,
            local_version: 0,
            window_id: "workbench".to_owned(),
            draft_model_overrides: BTreeMap::new(),
            draft_thinking_overrides: BTreeMap::new(),
            last_observed_draft_text: BTreeMap::new(),
            last_authoritative_target: None,
            last_observed_draft_generation: 0,
            authoritative_target_effect_installed: false,
        }
    }
}

impl ComposerState {
    /// Increments `layout_rev` AND invalidates any pending/presented ghost state whenever visual
    /// geometry, scroll, caret, or clip bounds change (`Prep-E`, `P2-4`).
    pub fn bump_layout_rev(&mut self) -> u64 {
        self.layout_rev = self.layout_rev.saturating_add(1);
        self.active_ghost_plan = None;
        self.pending_ghost_frame = None;
        self.ghost_tracker.clear();
        self.layout_rev
    }

    /// Synchronously invalidates ghost state whenever active thread/owner or draft changes externally
    /// (`P1-4`, `Prep-E`).
    pub fn invalidate_ghost_on_owner_or_draft_change(&mut self) {
        self.active_ghost_plan = None;
        self.pending_ghost_frame = None;
        self.consumed_ghost_key = None;
        self.ghost_tracker.clear();
        self.layout_rev = self.layout_rev.saturating_add(1);
    }

    /// Synchronously invalidates ghost-text presentation and advances `layout_rev` on blur,
    /// occlusion, or window switch (`Prep-E`).
    pub fn invalidate_ghost_on_window_blur(&mut self) {
        self.focused = false;
        self.active_ghost_plan = None;
        self.pending_ghost_frame = None;
        self.consumed_ghost_key = None;
        self.ghost_tracker.invalidate_on_window_blur();
        self.layout_rev = self.layout_rev.saturating_add(1);
    }

    /// Synchronously updates window active state; losing active state invalidates ghost state
    /// and advances `layout_rev` (`Prep-E`).
    pub fn set_window_active(&mut self, active: bool) {
        self.ghost_tracker.set_window_active(active);
        if !active {
            self.active_ghost_plan = None;
            self.pending_ghost_frame = None;
            self.consumed_ghost_key = None;
            self.layout_rev = self.layout_rev.saturating_add(1);
        }
    }

    /// Synchronously updates window occlusion state; becoming occluded invalidates ghost state
    /// and advances `layout_rev` (`Prep-E`).
    pub fn set_window_occluded(&mut self, occluded: bool) {
        self.ghost_tracker.set_window_occluded(occluded);
        if occluded {
            self.active_ghost_plan = None;
            self.pending_ghost_frame = None;
            self.consumed_ghost_key = None;
            self.layout_rev = self.layout_rev.saturating_add(1);
        }
    }

    /// Switches expected workbench window ID, invalidating ghost state and advancing `layout_rev`
    /// whenever the window ID genuinely changes (`Prep-E`).
    pub fn set_expected_window_id(&mut self, window_id: impl Into<String>) {
        let next = window_id.into();
        if self.window_id != next {
            self.window_id = next.clone();
            self.ghost_tracker.set_expected_window_id(next);
            self.active_ghost_plan = None;
            self.pending_ghost_frame = None;
            self.consumed_ghost_key = None;
            self.layout_rev = self.layout_rev.saturating_add(1);
        }
    }

    /// Records a skipped or failed frame so neither it nor any older frame can validate ghosts.
    pub fn record_ghost_frame_skipped_or_failed(&mut self, frame_id: u64) {
        self.ghost_tracker.record_frame_skipped_or_failed(frame_id);
        self.pending_ghost_frame = None;
        self.layout_rev = self.layout_rev.saturating_add(1);
    }

    /// Records a `StaleLocked` latch capturing immutable fingerprints for each locked annotation
    /// so explicit rebinding (changing target/range/quote) unlocks automatically (`P2-1`).
    pub fn record_stale_lock(
        &mut self,
        draft_key: &str,
        stale_ids: &[String],
        annotations: &[DraftAnnotation],
        reason: String,
    ) {
        let mut map = BTreeMap::new();
        for id in stale_ids {
            let fp = annotations
                .iter()
                .find(|a| &a.id == id)
                .map(StaleAnnotationFingerprint::from_annotation);
            map.insert(id.clone(), fp);
        }
        if !map.is_empty() {
            self.stale_locks.insert(
                draft_key.to_owned(),
                StaleLockLatch {
                    locked_annotations: map,
                    reason,
                },
            );
        }
    }

    /// Reconciles latched `StaleLocked` barriers against the draft's live annotations:
    /// removing or rebinding (mutating target/range/quote fingerprint) unlocks those IDs (`P2-1`).
    pub fn reconcile_stale_lock_for_draft(
        &mut self,
        draft_key: &str,
        live_annotations: &[DraftAnnotation],
    ) {
        let should_clear = self.stale_locks.get_mut(draft_key).is_some_and(|lock| {
            let live_by_id: HashMap<&str, StaleAnnotationFingerprint> = live_annotations
                .iter()
                .map(|a| {
                    (
                        a.id.as_str(),
                        StaleAnnotationFingerprint::from_annotation(a),
                    )
                })
                .collect();
            lock.locked_annotations.retain(|id, locked_fp| {
                let Some(live_fp) = live_by_id.get(id.as_str()) else {
                    return false;
                };
                match locked_fp {
                    Some(orig_fp) => orig_fp == live_fp,
                    None => true,
                }
            });
            lock.locked_annotations.is_empty()
        });
        if should_clear {
            self.stale_locks.remove(draft_key);
        }
    }

    /// Releases a specific annotation ID from the stale lock after an explicit user rebind/remove.
    pub fn unlock_stale_annotation(&mut self, draft_key: &str, annotation_id: &str) {
        let empty = self.stale_locks.get_mut(draft_key).is_some_and(|lock| {
            lock.locked_annotations.remove(annotation_id);
            lock.locked_annotations.is_empty()
        });
        if empty {
            self.stale_locks.remove(draft_key);
        }
    }

    /// Returns whether `draft_key` currently holds an unlifted `StaleLocked` barrier.
    pub fn has_stale_lock(&self, draft_key: &str) -> bool {
        self.stale_locks
            .get(draft_key)
            .is_some_and(|l| !l.locked_annotations.is_empty())
    }

    /// Clears scoped model & thinking overrides for `draft_key` (`P1-2`).
    pub fn clear_draft_config_overrides(&mut self, draft_key: &str) {
        self.draft_model_overrides.remove(draft_key);
        self.draft_thinking_overrides.remove(draft_key);
    }

    /// Inserts a pending preflight submission indexed by `snapshot.request_id`, replacing any
    /// superseded slot sharing the exact `(draft_key, source_queue_id)` key without disturbing
    /// concurrent waits on other owners or queue items (`P1-01`).
    ///
    /// Returns any superseded `request_id`s so callers can clean up their `PreflightRequestContext`.
    pub fn insert_pending_preflight(&mut self, snapshot: PendingSubmitSnapshot) -> Vec<u64> {
        let evicted =
            self.remove_pending_preflight_for_key(&snapshot.draft_key, snapshot.source_queue_id);
        self.pending_preflight_submits
            .insert(snapshot.request_id, snapshot);
        evicted
    }

    /// Removes and returns a pending preflight submission by exact `request_id` (`P1-01`).
    pub fn remove_pending_preflight_by_request(
        &mut self,
        request_id: u64,
    ) -> Option<PendingSubmitSnapshot> {
        self.pending_preflight_submits.remove(&request_id)
    }

    /// Removes all pending preflight submissions matching `(draft_key, source_queue_id)` and
    /// returns their removed `request_id`s (`P1-01`).
    pub fn remove_pending_preflight_for_key(
        &mut self,
        draft_key: &str,
        source_queue_id: Option<u64>,
    ) -> Vec<u64> {
        let doomed: Vec<u64> = self
            .pending_preflight_submits
            .iter()
            .filter(|(_, snap)| {
                snap.draft_key == draft_key && snap.source_queue_id == source_queue_id
            })
            .map(|(&req_id, _)| req_id)
            .collect();
        for req_id in &doomed {
            self.pending_preflight_submits.remove(req_id);
        }
        doomed
    }

    /// Removes all pending preflight submissions bound to `queue_id` and returns their `request_id`s (`P1-01`).
    pub fn remove_pending_preflight_for_queue_item(&mut self, queue_id: u64) -> Vec<u64> {
        let doomed: Vec<u64> = self
            .pending_preflight_submits
            .iter()
            .filter(|(_, snap)| snap.source_queue_id == Some(queue_id))
            .map(|(&req_id, _)| req_id)
            .collect();
        for req_id in &doomed {
            self.pending_preflight_submits.remove(req_id);
        }
        doomed
    }

    /// Removes all queued pending preflight submissions belonging to `owner_key` (used on pause,
    /// stop, archive, or cancellation) and returns their `request_id`s (`P1-01`).
    pub fn remove_pending_preflight_for_queue_owner(&mut self, owner_key: &str) -> Vec<u64> {
        let doomed: Vec<u64> = self
            .pending_preflight_submits
            .iter()
            .filter(|(_, snap)| {
                snap.source_queue_id.is_some()
                    && snap.payload.thread_id.as_deref().is_some_and(|tid| {
                        queue_owner_key(snap.payload.remote_host_id.as_deref(), tid) == owner_key
                    })
            })
            .map(|(&req_id, _)| req_id)
            .collect();
        for req_id in &doomed {
            self.pending_preflight_submits.remove(req_id);
        }
        doomed
    }

    /// Removes all pending preflight submissions belonging to a removed/revoked remote `host_id` (`P1-01`).
    pub fn remove_pending_preflight_for_remote_host(&mut self, host_id: &str) -> Vec<u64> {
        let clean = host_id.trim();
        let doomed: Vec<u64> = self
            .pending_preflight_submits
            .iter()
            .filter(|(_, snap)| {
                snap.payload
                    .remote_host_id
                    .as_deref()
                    .map(str::trim)
                    .is_some_and(|h| h == clean)
            })
            .map(|(&req_id, _)| req_id)
            .collect();
        for req_id in &doomed {
            self.pending_preflight_submits.remove(req_id);
        }
        doomed
    }

    /// Looks up a pending preflight submission by composite `(draft_key, source_queue_id)` key (`P1-01`).
    pub fn pending_preflight_for_key(
        &self,
        key: &PendingPreflightKey,
    ) -> Option<&PendingSubmitSnapshot> {
        self.pending_preflight_submits.values().find(|snap| {
            snap.draft_key == key.draft_key && snap.source_queue_id == key.source_queue_id
        })
    }

    /// Returns whether any pending preflight submission slot is currently waiting (`P1-01`).
    pub fn has_pending_preflight_submits(&self) -> bool {
        !self.pending_preflight_submits.is_empty()
    }
}

/// Optional reactive signals registered when `mount(cx)` attaches to an NSH owner.
#[derive(Clone, Copy)]
pub struct MountedComposerSignals {
    pub local_rev: Signal<u64>,
    pub ghost_rev: Signal<u64>,
    pub prediction_rev: Signal<u64>,
    pub queue_rev: Signal<u64>,
    pub overlay_local_rev: Signal<u64>,
}

/// Shared runtime container for one [`UiStore`] instance.
pub struct ComposerRuntime {
    pub state: RefCell<ComposerState>,
    pub mounted_signals: RefCell<Option<MountedComposerSignals>>,
}

impl ComposerRuntime {
    pub fn new() -> Self {
        Self {
            state: RefCell::new(ComposerState::default()),
            mounted_signals: RefCell::new(None),
        }
    }

    pub fn bump_local(&self) {
        {
            let mut st = self.state.borrow_mut();
            st.local_version = st.local_version.saturating_add(1);
        }
        if let Some(sigs) = *self.mounted_signals.borrow() {
            let next = sigs.local_rev.get_untracked().saturating_add(1);
            sigs.local_rev.set(next);
        }
    }

    pub fn bump_ghost(&self) {
        if let Some(sigs) = *self.mounted_signals.borrow() {
            let next = sigs.ghost_rev.get_untracked().saturating_add(1);
            sigs.ghost_rev.set(next);
        }
    }

    pub fn bump_prediction(&self) {
        if let Some(sigs) = *self.mounted_signals.borrow() {
            let next = sigs.prediction_rev.get_untracked().saturating_add(1);
            sigs.prediction_rev.set(next);
        }
    }

    pub fn bump_queue(&self) {
        if let Some(sigs) = *self.mounted_signals.borrow() {
            let next = sigs.queue_rev.get_untracked().saturating_add(1);
            sigs.queue_rev.set(next);
        }
    }

    pub fn bump_overlay_local(&self, store: &UiStore) {
        sync_store_overlay_flags(store, &self.state.borrow());
        if let Some(sigs) = *self.mounted_signals.borrow() {
            let next = sigs.overlay_local_rev.get_untracked().saturating_add(1);
            sigs.overlay_local_rev.set(next);
        }
        let next = store.signals.overlay_rev.get_untracked().saturating_add(1);
        store.signals.overlay_rev.set(next);
    }
}

impl Default for ComposerRuntime {
    fn default() -> Self {
        Self::new()
    }
}

struct RuntimeEntry {
    store_weak: Weak<UiStore>,
    runtime: Rc<ComposerRuntime>,
}

thread_local! {
    static COMPOSER_RUNTIMES: RefCell<HashMap<usize, RuntimeEntry>> = RefCell::new(HashMap::new());
}

/// Resolves or creates the [`ComposerRuntime`] uniquely bound to `store`.
/// Automatically prunes dropped stores so headless tests stay 100% isolated.
pub fn runtime_for_store(store: &Rc<UiStore>) -> Rc<ComposerRuntime> {
    let key = Rc::as_ptr(store) as usize;
    COMPOSER_RUNTIMES.with(|cell| {
        let mut map = cell.borrow_mut();
        map.retain(|_, entry| entry.store_weak.strong_count() > 0);
        if let Some(entry) = map.get(&key)
            && entry
                .store_weak
                .upgrade()
                .is_some_and(|existing| Rc::ptr_eq(&existing, store))
        {
            return Rc::clone(&entry.runtime);
        }
        let runtime = Rc::new(ComposerRuntime::new());
        map.insert(
            key,
            RuntimeEntry {
                store_weak: Rc::downgrade(store),
                runtime: Rc::clone(&runtime),
            },
        );
        runtime
    })
}

/// Looks up the already-installed [`ComposerRuntime`] for a `&UiStore` reference (used inside
/// `CoreEvent` observers, intent handlers, and preflight revalidation callbacks).
pub fn try_runtime_for_store_ref(store: &UiStore) -> Option<Rc<ComposerRuntime>> {
    let key = (store as *const UiStore) as usize;
    COMPOSER_RUNTIMES.with(|cell| {
        let map = cell.borrow();
        map.get(&key)
            .filter(|entry| entry.store_weak.strong_count() > 0)
            .map(|entry| Rc::clone(&entry.runtime))
    })
}

/// Routes an external [`GhostPresentReceipt`] (emitted by `202`/`216` via
/// `contracts::viewport::ghost_presented_receipt`) to matching live composer runtimes (`P2-2`).
///
/// Uses `try_borrow_mut` so direct synchronous confirmation paths never re-entrantly panic, and
/// NEVER synthesizes receipts without a genuine presented frame.
pub fn route_ghost_present_receipt_to_runtimes(receipt: &GhostPresentReceipt) {
    let runtimes: Vec<Rc<ComposerRuntime>> = COMPOSER_RUNTIMES.with(|cell| {
        cell.borrow()
            .values()
            .filter(|entry| entry.store_weak.strong_count() > 0)
            .map(|entry| Rc::clone(&entry.runtime))
            .collect()
    });
    for runtime in runtimes {
        let accepted = if let Ok(mut st) = runtime.state.try_borrow_mut() {
            if st.window_id == receipt.window_id
                && st
                    .active_ghost_plan
                    .as_ref()
                    .is_some_and(|plan| plan.key == receipt.key)
            {
                st.ghost_tracker.confirm_presented(receipt.clone())
            } else {
                false
            }
        } else {
            false
        };
        if accepted {
            runtime.bump_ghost();
        }
    }
}

/// Returns `true` when any global blocking modal overlay outside the composer is open (`P1-5`, `P2-5`).
pub fn has_blocking_modal_overlay(store: &UiStore) -> bool {
    let ov = store.overlays.borrow();
    ov.palette_open
        || ov.peer_manager_open
        || ov.rename_modal_open
        || ov.archive_confirm_open
        || ov.runtime_monitor_open
        || ov.import_sessions_open
        || ov.scratchpad_conflict_open
        || ov.lightbox_open
        || ov.dangerous_confirm_open
        || ov.slash_template_modal_open
}

/// Synchronizes WO-208's overlay & focus flags into `UiStore::overlays` so `shell`'s global
/// `EscStackState`, `ShellShortcutGuard`, and bare-key selection rules stay 100% consistent.
pub fn sync_store_overlay_flags(store: &UiStore, state: &ComposerState) {
    let mut overlays = store.overlays.borrow_mut();
    overlays.is_composing = state.composing;
    overlays.composer_focused = state.focused;
    overlays.slash_menu_open = state.slash_overlay.open;
    overlays.mention_menu_open = state.mention_overlay.open;
    overlays.composer_menu_open = state.open_popover.is_some();
    overlays.slash_template_modal_open = state.slash_template_modal.open;
    overlays.dangerous_confirm_open = state.pending_dangerous_permission.is_some()
        || state.slash_template_modal.pending_delete_confirm.is_some();
}
