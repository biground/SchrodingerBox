//! Single authoritative event reducer for `UiStore` (`WO-200 §6.2`, `F1`–`F7`).
//!
//! All `CoreEvent` variants flow through an exhaustive `match` here, mutating
//! `UiStore::model` / `UiStore::transient` under short `RefCell` borrows, returning explicit
//! [`StreamFlushOutcome`] for stream flushes, honoring search/page/selection ownership (`F4`),
//! resolving real transcript `item_id`s for in-place card/tool updates (`F5`), deferring tab
//! pruning until `PinnedThreadsHydrated` (`F6`), suppressing identical memory-sample refreshes
//! (`F6`), and never making competing `set_tray` calls (`F1`).

use std::collections::BTreeSet;
use std::time::Instant;

use workbench_core::command::{CoreEvent, UiCommand};
use workbench_core::lifecycle::DisconnectBannerState;
use workbench_core::model::{
    DEFAULT_TRANSCRIPT_PAGE_SIZE, SequencedTranscriptItem, StreamApplyResult, SubmitOrigin,
};
use workbench_core::peer::{RemoteResyncReason, RemoteThreadViewUpdate};

use crate::contracts::ports::{PageOutcomeKind, PageOutcomeNotice};
use crate::contracts::{PageConsumer, QUEUED_SUBMIT_ORIGIN_PREFIX, SearchConsumer};
use crate::shell::layout::should_auto_open_right_on_cold_start;
use crate::store::{
    BtwStreamState, DirtyFlags, ImportOutcomeAttribution, LatestSelectionTarget,
    LocalSessionsImportSummary, MonitorDisplayDigest, NextPromptsSnapshot, Origin, PageDirection,
    PendingCreateOrigin, PermissionedPairingCodePayload, ReadTrackMeta,
    RemoteDelegationsReconciledSnapshot, RemoteWorkspaceDirSnapshot, RemoteWorkspaceFileSnapshot,
    RowKey, ThreadTransitionRecord, UiStore,
};
use crate::theme::{
    TOAST_DEFAULT_DURATION, ToastTone, TurnOutcome, clear_thread_unread_preference,
    clear_unread_prefix_preference, hydrate_harness_defaults_if_unset, local_thread_pref_key,
    remote_thread_pref_key, retain_session_tabs_preference, set_thread_unread_preference,
};

use super::dispatch::{
    build_page_command, build_remote_page_command, dispatch_solicited_interaction_reconcile,
    drain_remote_pages_and_prune_backpressure, drain_remote_pages_for_hosts_and_prune_backpressure,
    drain_remote_pages_for_target_and_prune_backpressure, failed_page_outcome,
};
use super::stream::{LocalStreamFlush, RemoteStreamFlush, StreamDeltaKind};

/// Explicit result of applying one coalesced streaming flush (`P1-3`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StreamFlushOutcome {
    /// Applied to an in-memory resident transcript item; safe to advance `last_applied`.
    Applied,
    /// Target thread or item was not resident; caller must NOT advance `last_applied` or
    /// `committed_chunks`, and `(origin, thread_id)` has been flagged for page reload.
    NeedsPageReload { origin: Origin, thread_id: String },
}

/// Ordered side-effect queued during pure model reduction and executed after `batch` publish.
#[derive(Debug, Clone, PartialEq)]
pub enum EffectRequest {
    DispatchCommand(Box<UiCommand>),
    DispatchRemoteDisambiguationConfirm {
        host_id: String,
        thread_id: String,
        direction: PageDirection,
        generation: u64,
        command: Box<UiCommand>,
    },
    DispatchTrackedRead {
        command: Box<UiCommand>,
        read_track: ReadTrackMeta,
    },
    ShowToast {
        tone: ToastTone,
        message: String,
        dedup_key: Option<String>,
    },
    RebindRemoteStreamScope {
        host_id: String,
        thread_id: String,
    },
    ClearRemoteStreamScope,
    EmitPageOutcome(PageOutcomeNotice),
    SolicitInteractionReconcile {
        ticket: u64,
        local_thread_ids: Vec<String>,
        remote_targets: Vec<(String, Option<String>, String)>,
    },
    PumpSerializedRemoteInteraction {
        host_id: String,
        thread_id: String,
    },
    NotifyObservers {
        event: Box<CoreEvent>,
        transition: Option<ThreadTransitionRecord>,
    },
    StopPump,
}

/// Commits one coalesced [`LocalStreamFlush`] into `UiStore::model` and marks only the
/// affected row's `content_rev` (or rebuilds the thread's row list on append).
///
/// Returns [`StreamFlushOutcome::NeedsPageReload`] when the target thread is non-resident (`P1-3`).
pub fn apply_local_stream_flush(
    ui: &UiStore,
    flush: &LocalStreamFlush,
    dirty: &mut DirtyFlags,
) -> StreamFlushOutcome {
    let apply_result = {
        let mut model = ui.model.borrow_mut();
        match flush.kind {
            StreamDeltaKind::AssistantText => model.apply_stream_batch(&flush.as_stream_batch()),
            StreamDeltaKind::ReasoningSummary => {
                model.apply_reasoning_delta(&flush.thread_id, &flush.item_id, &flush.delta, true)
            }
            StreamDeltaKind::ReasoningDetail => {
                model.apply_reasoning_delta(&flush.thread_id, &flush.item_id, &flush.delta, false)
            }
            StreamDeltaKind::ToolOutput => {
                model.apply_tool_output_delta(&flush.thread_id, &flush.item_id, &flush.delta)
            }
        }
    };

    let row_key = RowKey::local(flush.thread_id.clone(), flush.item_id.clone());
    match apply_result {
        Some(StreamApplyResult::UpdatedExisting { .. }) => {
            dirty.mark_row_content(row_key);
            StreamFlushOutcome::Applied
        }
        Some(StreamApplyResult::AppendedNew { .. }) => {
            dirty.mark_thread_list_rebuild(Origin::Local, flush.thread_id.clone());
            dirty.mark_row_content(row_key);
            StreamFlushOutcome::Applied
        }
        None => {
            if ui.mark_thread_needs_page_reload(Origin::Local, flush.thread_id.clone()) {
                dirty.needs_page_reload = true;
            }
            StreamFlushOutcome::NeedsPageReload {
                origin: Origin::Local,
                thread_id: flush.thread_id.clone(),
            }
        }
    }
}

/// Commits one coalesced [`RemoteStreamFlush`] into the open remote thread view.
///
/// Returns [`StreamFlushOutcome::NeedsPageReload`] when the remote view is not resident (`P1-3`).
pub fn apply_remote_stream_flush(
    ui: &UiStore,
    flush: &RemoteStreamFlush,
    dirty: &mut DirtyFlags,
) -> StreamFlushOutcome {
    let update = flush.to_view_update();
    let apply_result = ui.model.borrow_mut().apply_remote_thread_stream_delta(
        &flush.host_id,
        &flush.thread_id,
        &update,
    );
    let origin = Origin::Remote {
        host: flush.host_id.clone(),
    };
    let row_key = RowKey::remote(
        flush.host_id.clone(),
        flush.thread_id.clone(),
        flush.item_id.clone(),
    );
    match apply_result {
        Some(StreamApplyResult::UpdatedExisting { .. }) => {
            dirty.mark_row_content(row_key);
            StreamFlushOutcome::Applied
        }
        Some(StreamApplyResult::AppendedNew { .. }) => {
            dirty.mark_thread_list_rebuild(origin, flush.thread_id.clone());
            dirty.mark_row_content(row_key);
            StreamFlushOutcome::Applied
        }
        None => {
            if ui.mark_thread_needs_page_reload(origin.clone(), flush.thread_id.clone()) {
                dirty.needs_page_reload = true;
            }
            StreamFlushOutcome::NeedsPageReload {
                origin,
                thread_id: flush.thread_id.clone(),
            }
        }
    }
}

/// Single authoritative reducer translating one [`CoreEvent`] into `WorkbenchStore` mutations,
/// Stage 2 transient payload updates, fine-grained [`DirtyFlags`], and ordered [`EffectRequest`] items.
pub fn reduce(
    ui: &UiStore,
    event: CoreEvent,
    dirty: &mut DirtyFlags,
    effects: &mut Vec<EffectRequest>,
) {
    ui.page_coordinator.borrow_mut().last_page_event_isolated = false;
    let mut observer_clone = (!ui.event_observers.is_empty()).then(|| event.clone());
    let mut emitted_transition: Option<ThreadTransitionRecord> = None;
    let mut suppress_isolated_page_observer = false;

    match event {
        CoreEvent::InitialStateLoaded(snapshot) => {
            if !snapshot.harness_defaults.is_empty() {
                let _ = hydrate_harness_defaults_if_unset(&snapshot.harness_defaults);
            }
            let loaded_local_ids: Vec<String> = snapshot
                .threads_page
                .threads
                .iter()
                .map(|t| t.id.clone())
                .collect();
            let explicit_override = *ui.lifecycle_mode_explicit.borrow();
            let current_bg = ui.signals.background_host_mode.get_untracked();
            let authoritative_prefs = ui.sync_preferences_from_authoritative();
            let (effective_bg, has_pending, workspace_changed) = {
                let mut model = ui.model.borrow_mut();
                let prev_workspace_id = model.active_workspace_id.clone();
                // F6: synchronize pinned & session-tab retention sets before applying initial snapshot.
                crate::store::sync_model_retention_sets(&mut model, &authoritative_prefs);
                model.apply_initial_snapshot(snapshot);
                if explicit_override {
                    model.set_background_host_mode(current_bg);
                }
                let pending = model
                    .threads
                    .iter()
                    .any(|t| !t.pending_interactions.is_empty())
                    || model
                        .active_display_thread()
                        .is_some_and(|t| !t.pending_interactions.is_empty());
                let ws_changed = model.active_workspace_id != prev_workspace_id;
                (model.background_host_mode, pending, ws_changed)
            };
            if workspace_changed {
                let _ = ui.invalidate_local_new_draft_permission();
                dirty.transient = true;
            }
            *ui.initial_state_loaded.borrow_mut() = true;
            *ui.startup_retry_dispatched.borrow_mut() = false;
            ui.transient.borrow_mut().startup_error = None;
            // F1: update reactive signal ONLY; App root's sole tray effect calls `set_tray` / `set_quit_mode`.
            ui.signals.background_host_mode.set(effective_bg);

            // Sync session tabs from authoritative preferences before reconciling paired peers.
            ui.session_tabs
                .borrow_mut()
                .sync_from_preferences(&authoritative_prefs);

            // R2-06: `InitialStateLoaded` carries the authoritative full paired-peer table (even
            // when empty after removing the last peer). Converge invalid remote active targets,
            // tabs, in-flight opens, and backpressured navigation BEFORE building any recovery
            // reload command or startup active-tab load!
            reconcile_authoritative_paired_peers(ui, dirty, effects);

            // F6 / R2-06 / P2-05: do NOT prune persisted off-page tabs while `PinnedThreadsHydrated`
            // is still pending; when hydration is NOT pending, persist reconciled pruning back to
            // authoritative preferences so revoked/deleted tabs never resurrect on later tab ops.
            let awaiting_hydration = *ui.pending_initial_hydration.borrow();
            let pruned_tabs: Option<Vec<String>> = {
                let model = ui.model.borrow();
                let mut tabs = ui.session_tabs.borrow_mut();
                if !awaiting_hydration {
                    let has_authoritative_store = !model.threads.is_empty()
                        || !model.archived_threads.is_empty()
                        || !model.paired_peers.is_empty();
                    let changed = tabs.reconcile_with_store(&model);
                    (changed && has_authoritative_store).then(|| tabs.tabs.clone())
                } else {
                    None
                }
            };
            if let Some(valid_tabs) = pruned_tabs {
                let _ = retain_session_tabs_preference(|k| valid_tabs.iter().any(|v| v == k));
                let synced = ui.sync_preferences_from_authoritative();
                ui.session_tabs.borrow_mut().sync_from_preferences(&synced);
            }

            // R2-03: list snapshots (`InitialStateLoaded` / `RemoteHostThreadsLoaded`) can reveal
            // older pages or different search filters and therefore MUST NEVER auto-clear
            // `ExpiredAwaitingVerification` or auto-pop `unresolved_expired_remote_creates`; emit
            // a non-destructive verification reminder only.
            if maybe_reconcile_expired_remote_create_from_model(ui) {
                dirty.composer = true;
                dirty.transient = true;
            }

            // B05: if an accepted local-session import was in flight across `SubscriberFrame::Lagged`,
            // its completion/error reply may have been dropped in the lagged window; unlock the modal
            // into `OutcomeUncertain` against this authoritative snapshot without replaying writes!
            {
                let uncertain_batch = {
                    let mut tr = ui.transient.borrow_mut();
                    if tr.import_lagged_while_in_flight {
                        let seq = tr
                            .accepted_in_flight_import_seq
                            .take()
                            .unwrap_or(tr.import_dispatch_seq);
                        tr.import_lagged_while_in_flight = false;
                        tr.last_import_dispatch_receipt = None;
                        Some(seq)
                    } else {
                        None
                    }
                };
                if let Some(batch_seq) = uncertain_batch {
                    ui.record_import_uncertain_outcome(
                        batch_seq,
                        "事件流重同步期间导入回执已跳过，已按最新会话快照刷新状态；请核对列表后再决定是否操作"
                            .to_owned(),
                    );
                    dirty.overlay = true;
                    dirty.transient = true;
                }
            }
            // G03: record the authoritative page-0 local thread IDs from `InitialStateLoaded` so
            // recovery hydration tracks only off-page targets and can cleanly evict confirmed-absent
            // ghost threads cached across `Lagged`.
            ui.transient.borrow_mut().last_initial_state_page0_local_ids =
                loaded_local_ids.iter().cloned().collect();
            // C06: `InitialStateLoaded` ONLY reconciles LOCAL threads actually present in this
            // snapshot (and ONLY unlocks uncertain local entries when carrying the post-`Lagged`
            // `lag_ticket`). It MUST NEVER unlock remote (`host_id.is_some()`) uncertain interactions!
            let lag_ticket = ui
                .transient
                .borrow_mut()
                .pending_lag_reconcile_ticket
                .take();
            if ui.reconcile_local_threads_interactions(&loaded_local_ids, lag_ticket) > 0 {
                dirty.workspace = true;
                dirty.transient = true;
            }

            // R2-06: immediately load the transcript body for a persisted active tab that is
            // already resident in page 0 (or remote peer), without blocking on `PinnedThreadsHydrated`;
            // genuinely off-page local active tabs leave `startup_active_tab_loaded == false` and
            // are scheduled once `PinnedThreadsHydrated` delivers them.
            maybe_schedule_startup_active_tab_load(ui, effects);

            // F7: run the one-shot `vw >= 1560 && has_pending` cold-start right-panel decision once.
            maybe_apply_cold_start_right_panel(ui, has_pending, dirty);

            dirty.app = true;
            dirty.sidebar = true;
            dirty.session_tabs = true;
            dirty.composer = true;
            dirty.workspace = true;
            dirty.peers = true;
            dirty.settings = true;
            dirty.active_thread_changed = true;
        }
        CoreEvent::PinnedThreadsHydrated { threads } => {
            let (
                pump_matched,
                classified_by_pump,
                confirmed_absent_ids,
                followup_ids,
                is_partial_recovery,
                is_unconfirmed_exit,
                recovery_absent_ids,
            ) = {
                let mut tr = ui.transient.borrow_mut();
                (
                    tr.current_frame_matched_hydrate_permit.take(),
                    std::mem::take(&mut tr.current_frame_hydrate_classified_by_pump),
                    std::mem::take(&mut tr.current_frame_hydrate_confirmed_absent_ids),
                    tr.current_frame_hydrate_followup_ids.take(),
                    std::mem::take(&mut tr.current_frame_partial_recovery_hydrate),
                    std::mem::take(&mut tr.current_frame_recovery_unconfirmed_exit),
                    std::mem::take(&mut tr.current_frame_recovery_absent_ids),
                )
            };
            // G03: keep `pending_initial_hydration == true` while only a partial recovery
            // hydration summary arrived so uncovered tabs (e.g. target B) are NEVER pruned early!
            if !is_partial_recovery {
                *ui.pending_initial_hydration.borrow_mut() = false;
            }
            let hydrated_ids: Vec<String> = threads.iter().map(|t| t.id.clone()).collect();
            let mut has_authoritative_store = {
                let mut model = ui.model.borrow_mut();
                model.apply_hydrated_pinned_threads(threads);
                !model.threads.is_empty() || !model.archived_threads.is_empty()
            };
            // G03 + I02: when completing recovery hydration confirms expected off-page thread(s)
            // are absent/archived (strictly via empty chunk proof, never unconfirmed exit), evict
            // any pre-`Lagged` ghost cache entry from `model.threads` BEFORE interaction lock
            // cleanup and tab reconciliation so archived threads never retain stale locks!
            if !is_partial_recovery && !recovery_absent_ids.is_empty() {
                let page0_ids = ui
                    .transient
                    .borrow()
                    .last_initial_state_page0_local_ids
                    .clone();
                let confirmed_absent: BTreeSet<&str> = recovery_absent_ids
                    .iter()
                    .filter(|id| {
                        !page0_ids.contains(id.as_str()) && !hydrated_ids.iter().any(|h| h == *id)
                    })
                    .map(String::as_str)
                    .collect();
                if !confirmed_absent.is_empty() {
                    let mut model = ui.model.borrow_mut();
                    let viewing_archived_id =
                        model.viewing_archived_thread.as_ref().map(|t| t.id.clone());
                    model.threads.retain(|t| {
                        !confirmed_absent.contains(t.id.as_str())
                            || viewing_archived_id.as_deref() == Some(t.id.as_str())
                    });
                    if model.active_thread_id.as_deref().is_some_and(|id| {
                        confirmed_absent.contains(id) && viewing_archived_id.as_deref() != Some(id)
                    }) {
                        model.active_thread_id = None;
                    }
                    has_authoritative_store = true;
                }
            }
            // C04 + C06 + E04 + G03 + I02 + M02 + M03 + M04:
            // When `classified_by_pump == true`, `PumpDriver::recovery` is the SOLE owner of
            // hydrate batch classification — NEVER fall back to `UiStore`'s bare permit matcher!
            // Complete solicited permits are removed wholesale (zero un-dispatched remnants).
            let (reconcile_ids, confirmed_ticket, solicited_absent_ids) =
                if let Some((ticket, covered)) = pump_matched {
                    ui.remove_solicited_hydrate_permit_completely(ticket);
                    (
                        covered.into_iter().collect(),
                        Some(ticket),
                        confirmed_absent_ids,
                    )
                } else if !classified_by_pump
                    && let Some((ticket, covered)) =
                        ui.consume_matching_solicited_hydrate_permit(&hydrated_ids)
                {
                    let absent = if hydrated_ids.is_empty() {
                        covered.clone()
                    } else {
                        Vec::new()
                    };
                    (covered, Some(ticket), absent)
                } else if is_partial_recovery {
                    let lag_ticket = ui.transient.borrow().pending_lag_hydrate_reconcile_ticket;
                    (hydrated_ids.clone(), lag_ticket, Vec::new())
                } else {
                    let lag_ticket = ui
                        .transient
                        .borrow_mut()
                        .pending_lag_hydrate_reconcile_ticket
                        .take();
                    (hydrated_ids.clone(), lag_ticket, Vec::new())
                };
            let mut reconciled =
                ui.reconcile_local_threads_interactions(&reconcile_ids, confirmed_ticket);
            if confirmed_ticket.is_some() {
                if !solicited_absent_ids.is_empty() {
                    reconciled += ui.clear_absent_local_thread_interactions(&solicited_absent_ids);
                }
                if !is_partial_recovery && !recovery_absent_ids.is_empty() {
                    reconciled += ui.clear_absent_local_thread_interactions(&recovery_absent_ids);
                }
            }
            if let Some((followup_ticket, followup_local_ids)) = followup_ids
                && !followup_local_ids.is_empty()
            {
                effects.push(EffectRequest::SolicitInteractionReconcile {
                    ticket: followup_ticket,
                    local_thread_ids: followup_local_ids,
                    remote_targets: Vec::new(),
                });
            }
            if reconciled > 0 {
                dirty.workspace = true;
                dirty.transient = true;
            }
            let pruned_tabs: Option<Vec<String>> = if is_partial_recovery || is_unconfirmed_exit {
                None
            } else {
                let model = ui.model.borrow();
                let mut tabs = ui.session_tabs.borrow_mut();
                let changed = tabs.reconcile_with_store(&model);
                (changed && has_authoritative_store).then(|| tabs.tabs.clone())
            };
            // Persist calibrated tabs only when store has authoritative data (never write empty
            // recovery snapshots back to disk, `F6`).
            if let Some(valid_tabs) = pruned_tabs {
                let _ = retain_session_tabs_preference(|k| valid_tabs.iter().any(|v| v == k));
                let synced = ui.sync_preferences_from_authoritative();
                ui.session_tabs.borrow_mut().sync_from_preferences(&synced);
            }
            // R2-06: if startup active-tab load waited for off-page hydration, trigger it now.
            maybe_schedule_startup_active_tab_load(ui, effects);
            dirty.sidebar = true;
            dirty.session_tabs = true;
        }
        CoreEvent::WorkspaceOpened { project, projects } => {
            ui.model
                .borrow_mut()
                .apply_workspace_opened(project, projects);
            // WO-209c / R2-P1-01: authoritative workspace activation/switch invalidates any
            // staged local Codex new-draft permission and advances draft generation.
            let _ = ui.invalidate_local_new_draft_permission();
            dirty.sidebar = true;
            dirty.workspace = true;
            dirty.composer = true;
            dirty.settings = true;
            dirty.transient = true;
        }
        CoreEvent::WorkspaceRemoved {
            project_id,
            projects,
            shared_workspaces,
            ..
        } => {
            let workspace_changed = {
                let mut model = ui.model.borrow_mut();
                let prev_workspace_id = model.active_workspace_id.clone();
                model.apply_workspace_removed(&project_id, projects, shared_workspaces);
                model.active_workspace_id != prev_workspace_id || prev_workspace_id == project_id
            };
            if workspace_changed {
                let _ = ui.invalidate_local_new_draft_permission();
                dirty.composer = true;
                dirty.transient = true;
            }
            dirty.sidebar = true;
            dirty.workspace = true;
            dirty.peers = true;
            dirty.settings = true;
        }
        CoreEvent::ThreadCreated { thread, tail_page } => {
            let tid = thread.id.clone();
            let (pending, reconciled_expired) = {
                let mut slot = ui.pending_thread_create.borrow_mut();
                if slot
                    .as_ref()
                    .is_some_and(|p| p.origin == PendingCreateOrigin::Local && p.is_accepted())
                {
                    (slot.take(), false)
                } else if slot.as_ref().is_some_and(|p| {
                    p.origin == PendingCreateOrigin::Local && p.is_expired_awaiting_verification()
                }) {
                    let _ = slot.take();
                    (None, true)
                } else {
                    (None, false)
                }
            };
            if reconciled_expired {
                // R2-03: late local creation during `ExpiredAwaitingVerification` only updates
                // background sidebar summary — never clears current draft or steals focus.
                let mut model = ui.model.borrow_mut();
                model.threads.retain(|t| t.id != tid);
                model.threads.insert(0, thread);
                {
                    let mut tr = ui.transient.borrow_mut();
                    tr.last_submit_rejection = None;
                    tr.remote_create_verification_notice = None;
                }
                dirty.sidebar = true;
                dirty.composer = true;
                dirty.transient = true;
            } else {
                let switched_away = match ui.latest_selection.borrow().as_ref() {
                    Some(LatestSelectionTarget::Thread {
                        host_id, thread_id, ..
                    }) => !(host_id.is_none() && thread_id == &tid),
                    Some(LatestSelectionTarget::NewThread {
                        generation,
                        host_id,
                        ..
                    }) => {
                        host_id.is_some()
                            || pending
                                .as_ref()
                                .is_some_and(|p| *generation > p.selection_gen)
                    }
                    None => false,
                };

                if switched_away {
                    // R2-03: user already navigated to another thread B while creation was in flight;
                    // update sidebar list in background without stealing active view!
                    let mut model = ui.model.borrow_mut();
                    if let Some(ref p) = pending
                        && !p.is_queued_submit
                    {
                        let owner = (!p.draft_key.is_empty()).then_some(p.draft_key.as_str());
                        if model.clear_draft_if_version_matches(owner, p.draft_version) {
                            ui.record_draft_saved(&p.draft_key, p.draft_version, true);
                        }
                    }
                    model.threads.retain(|t| t.id != tid);
                    model.threads.insert(0, thread);
                    dirty.sidebar = true;
                    dirty.composer = true;
                } else {
                    {
                        let mut model = ui.model.borrow_mut();
                        model.apply_thread_tail_page(thread, tail_page, None);
                        if let Some(ref p) = pending
                            && !p.is_queued_submit
                        {
                            let owner = (!p.draft_key.is_empty()).then_some(p.draft_key.as_str());
                            if model.clear_draft_if_version_matches(owner, p.draft_version) {
                                ui.record_draft_saved(&p.draft_key, p.draft_version, true);
                            }
                        }
                    }
                    // R2-03: transition `latest_selection` from `NewThread` -> concrete local `Thread`.
                    let next_gen = ui.next_request_generation();
                    *ui.latest_selection.borrow_mut() = Some(LatestSelectionTarget::Thread {
                        host_id: None,
                        shared_workspace_id: None,
                        thread_id: tid.clone(),
                        target_local_seq: None,
                        generation: next_gen,
                    });
                    ui.clear_reopening_remote_without_selection();
                    ui.notify_recovery_target(Some(tid.clone()), None, None);
                    let _ = ui.clear_thread_needs_page_reload(&Origin::Local, &tid);
                    for (req, sw_id) in drain_remote_pages_and_prune_backpressure(ui, None, true) {
                        effects.push(EffectRequest::EmitPageOutcome(failed_page_outcome(
                            &req,
                            sw_id,
                            "远端会话视图已切换或关闭，历史分页已取消",
                        )));
                    }
                    prune_remote_page_effects(ui, effects);
                    let pref_key = local_thread_pref_key(&tid);
                    let _ = clear_thread_unread_preference(&pref_key);
                    if !ui.open_and_activate_session_tab(pref_key) {
                        ui.set_session_tab_active_authoritative(None);
                    }
                    dirty.mark_thread_list_rebuild(Origin::Local, tid.clone());
                    dirty.mark_refresh_mounted_thread(Origin::Local, tid);
                    dirty.evict_non_resident_rows = true;
                    dirty.sidebar = true;
                    dirty.session_tabs = true;
                    dirty.composer = true;
                    dirty.workspace = true;
                    dirty.prompt_rail = true;
                    dirty.active_thread_changed = true;
                }
            }
        }
        CoreEvent::ThreadSelected {
            thread,
            tail_page,
            draft,
            usage,
        } => {
            let tid = thread.id.clone();
            // F4 / P2-3: check whether user has already selected a newer different target or
            // explicitly entered NewThread empty state.
            let stale_selection = ui
                .latest_selection
                .borrow()
                .as_ref()
                .is_some_and(|sel| !sel.matches_local(&tid));
            if stale_selection {
                // Non-active late response: update summary only, never steal active focus.
                // C03 + C06: scope RefMut tightly and NEVER reconcile uncertain interactions on a
                // stale selection reply (prevents both RefCell double-borrow panic and premature unlock).
                {
                    let mut model = ui.model.borrow_mut();
                    if let Some(existing) = model.threads.iter_mut().find(|t| t.id == tid) {
                        existing.title = thread.title;
                        existing.state = thread.state;
                        existing.updated_label = thread.updated_label;
                        existing.updated_at_ms = thread.updated_at_ms;
                        existing.pending_interactions = thread.pending_interactions;
                    }
                }
                dirty.sidebar = true;
            } else {
                {
                    let mut model = ui.model.borrow_mut();
                    model.apply_thread_tail_page(thread, tail_page, draft);
                    if let Some(usage_snap) = usage {
                        model.apply_thread_usage_updated(&tid, usage_snap);
                    }
                }
                // C06: reconcile strictly this local thread `tid`, unlocking uncertain entries
                // only when a select command accepted after `marked_ticket` confirmed freshness.
                let confirmed_ticket = ui.take_local_select_reconcile_ticket(&tid);
                if ui.reconcile_local_threads_interactions(
                    std::slice::from_ref(&tid),
                    confirmed_ticket,
                ) > 0
                {
                    dirty.workspace = true;
                    dirty.transient = true;
                }
                // C01 + G01: switching to an active local thread closes any remote view; drain all
                // tracked remote pagination waits and prune pending remote page effects.
                for (req, sw_id) in drain_remote_pages_and_prune_backpressure(ui, None, true) {
                    effects.push(EffectRequest::EmitPageOutcome(failed_page_outcome(
                        &req,
                        sw_id,
                        "远端会话视图已切换或关闭，历史分页已取消",
                    )));
                }
                prune_remote_page_effects(ui, effects);
                // R2-04: invalidate/re-queue any in-flight Transcript pagination whose cursor no
                // longer matches the newly landed transcript window boundaries.
                reconcile_transcript_pagination_on_window_replace(ui, &tid, effects);
                let _ = ui.clear_thread_needs_page_reload(&Origin::Local, &tid);
                let pref_key = local_thread_pref_key(&tid);
                let _ = clear_thread_unread_preference(&pref_key);
                // F6 / R2-06: single authoritative open + activate mutation; when full (64 cap)
                // rejects the 65th tab, honestly clear `session_tab_active` to `None`.
                if !ui.open_and_activate_session_tab(pref_key) {
                    ui.set_session_tab_active_authoritative(None);
                }
                effects.push(EffectRequest::ClearRemoteStreamScope);
                dirty.mark_thread_list_rebuild(Origin::Local, tid.clone());
                dirty.mark_refresh_mounted_thread(Origin::Local, tid);
                dirty.evict_non_resident_rows = true;
                dirty.sidebar = true;
                dirty.session_tabs = true;
                dirty.composer = true;
                dirty.workspace = true;
                dirty.usage = true;
                dirty.prompt_rail = true;
                dirty.active_thread_changed = true;
            }
        }
        CoreEvent::ThreadTailPageLoaded { thread, tail_page } => {
            let tid = thread.id.clone();
            // F4 / P2-3: if the user switched away (e.g. rollback reply for A arriving after
            // switching to B, viewing a remote thread, or entering NewThread empty state),
            // NEVER steal focus or overwrite `active_thread_id`.
            let is_current_local_target = {
                let latest_matches = ui
                    .latest_selection
                    .borrow()
                    .as_ref()
                    .is_none_or(|sel| sel.matches_local(&tid));
                let model = ui.model.borrow();
                let active_matches = model.active_remote_thread.is_none()
                    && (model.active_thread_id.is_none()
                        || model.active_thread_id.as_deref() == Some(tid.as_str()));
                latest_matches && active_matches
            };

            if !is_current_local_target {
                {
                    let mut model = ui.model.borrow_mut();
                    if let Some(existing) = model.threads.iter_mut().find(|t| t.id == tid) {
                        existing.title = thread.title;
                        existing.state = thread.state;
                        existing.updated_label = thread.updated_label;
                        existing.updated_at_ms = thread.updated_at_ms;
                        existing.pending_interactions = thread.pending_interactions;
                        existing.total_transcript_items = tail_page.total_items;
                    }
                }
                if ui.mark_thread_needs_page_reload(Origin::Local, tid) {
                    dirty.needs_page_reload = true;
                }
                dirty.sidebar = true;
            } else {
                ui.model
                    .borrow_mut()
                    .apply_thread_tail_page(thread, tail_page, None);
                // R2-04: invalidate/re-queue any in-flight Transcript pagination whose cursor no
                // longer matches the newly landed transcript window boundaries.
                reconcile_transcript_pagination_on_window_replace(ui, &tid, effects);
                let _ = ui.clear_thread_needs_page_reload(&Origin::Local, &tid);
                dirty.mark_thread_list_rebuild(Origin::Local, tid.clone());
                // F5: same-key authoritative page replacement refreshes already-mounted rows.
                dirty.mark_refresh_mounted_thread(Origin::Local, tid);
                dirty.evict_non_resident_rows = true;
                dirty.sidebar = true;
                dirty.workspace = true;
                dirty.prompt_rail = true;
                dirty.active_thread_changed = true;
            }
        }
        CoreEvent::SearchResults(page) => {
            // R2-04: while post-Lagged FIFO snapshot fence or unconfirmed live-channel lag is
            // active, any arriving `SearchResults` cannot prove post-Lagged freshness — drop!
            if ui.search_coordinator.borrow().is_read_isolated() {
                return;
            }
            // F4 / R2-04: verify consumer ownership, active generation, and `(query, inbox, page,
            // page_size)` BEFORE mutating `WorkbenchStore`; Palette results NEVER touch sidebar!
            let (matched_req, is_valid_gen, unsolicited_fallback, next_queued) = {
                let mut coord = ui.search_coordinator.borrow_mut();
                let matches_page = |req: &crate::store::ActiveSearchRequest| {
                    req.query == page.query
                        && req.inbox_only == page.inbox_only
                        && req.page == page.page
                        && req.page_size == page.page_size
                };
                let taken_req = if coord.in_flight.as_ref().is_some_and(matches_page) {
                    coord.in_flight.take()
                } else if coord.in_flight.is_none()
                    && coord.pending_dispatch.as_ref().is_some_and(|req| {
                        matches_page(req)
                            && !has_queued_read_backpressure(
                                ui,
                                &ReadTrackMeta::Search {
                                    consumer: req.consumer,
                                    generation: req.generation,
                                },
                            )
                    })
                {
                    coord.pending_dispatch.take()
                } else {
                    None
                };
                if let Some(req) = taken_req {
                    let valid = req.generation == coord.current_generation(req.consumer);
                    let next = if !coord.is_busy() {
                        coord.take_next_queued()
                    } else {
                        None
                    };
                    if let Some(ref n) = next {
                        coord.pending_dispatch = Some(n.clone());
                        *ui.active_search.borrow_mut() = Some(n.clone());
                    } else if !coord.is_busy() {
                        *ui.active_search.borrow_mut() = None;
                    }
                    (Some(req), valid, false, next)
                } else if coord.in_flight.is_none() && coord.pending_dispatch.is_none() {
                    let unsolicited =
                        coord.sidebar_generation == 0 && coord.palette_generation == 0;
                    (None, unsolicited, unsolicited, None)
                } else {
                    (None, false, false, None)
                }
            };

            if let Some(req) = matched_req {
                if is_valid_gen {
                    match req.consumer {
                        SearchConsumer::Palette => {
                            if ui.overlays.borrow().palette_open {
                                let mut tr = ui.transient.borrow_mut();
                                tr.palette_search_results = Some(page);
                                tr.palette_search_result_seq =
                                    tr.palette_search_result_seq.saturating_add(1);
                                tr.palette_search_result_generation = req.generation;
                                tr.palette_search_error = None;
                                dirty.overlay = true;
                                dirty.transient = true;
                            }
                        }
                        SearchConsumer::Sidebar => {
                            {
                                let mut tr = ui.transient.borrow_mut();
                                tr.sidebar_search_results = Some(page.clone());
                                tr.sidebar_search_result_seq =
                                    tr.sidebar_search_result_seq.saturating_add(1);
                                tr.sidebar_search_result_generation = req.generation;
                                tr.sidebar_search_error = None;
                            }
                            let append = page.page > 0;
                            ui.model.borrow_mut().apply_search_page(page, append);
                            dirty.sidebar = true;
                            dirty.transient = true;
                        }
                    }
                }
            } else if unsolicited_fallback {
                let sidebar_gen = ui.search_coordinator.borrow().sidebar_generation;
                {
                    let mut tr = ui.transient.borrow_mut();
                    tr.sidebar_search_results = Some(page.clone());
                    tr.sidebar_search_result_seq = tr.sidebar_search_result_seq.saturating_add(1);
                    tr.sidebar_search_result_generation = sidebar_gen;
                    tr.sidebar_search_error = None;
                }
                let append = page.page > 0;
                ui.model.borrow_mut().apply_search_page(page, append);
                dirty.sidebar = true;
                dirty.transient = true;
            }

            if let Some(next) = next_queued {
                let read_track = ReadTrackMeta::Search {
                    consumer: next.consumer,
                    generation: next.generation,
                };
                effects.push(EffectRequest::DispatchTrackedRead {
                    command: Box::new(UiCommand::SearchThreads {
                        query: next.query,
                        inbox_only: next.inbox_only,
                        page: next.page,
                        page_size: next.page_size,
                    }),
                    read_track,
                });
            }
        }
        CoreEvent::OlderTranscriptPageLoaded(page) => {
            // R2-04: while post-Lagged FIFO snapshot fence or unconfirmed live-channel lag is
            // active, any arriving older/until-seq page (including overlapping cursors or empty
            // pages) cannot prove post-Lagged freshness — drop!
            {
                let mut coord = ui.page_coordinator.borrow_mut();
                if coord.is_read_isolated() {
                    coord.last_page_event_isolated = true;
                    return;
                }
            }
            let tid = page.thread_id.clone();
            let (matched_req, is_valid_gen, unsolicited_fallback) = {
                let mut coord = ui.page_coordinator.borrow_mut();
                let matches_older = |req: &crate::store::ActivePageRequest| {
                    req.thread_id == tid && page.latest_seq.is_none_or(|s| s < req.cursor_seq)
                };
                let taken_req = if coord.older_in_flight.as_ref().is_some_and(matches_older) {
                    coord.older_in_flight.take()
                } else if coord.older_in_flight.is_none()
                    && coord.older_pending_dispatch.as_ref().is_some_and(|req| {
                        matches_older(req)
                            && !has_queued_read_backpressure(
                                ui,
                                &ReadTrackMeta::Page {
                                    consumer: req.consumer,
                                    direction: PageDirection::Older,
                                    generation: req.generation,
                                },
                            )
                    })
                {
                    coord.older_pending_dispatch.take()
                } else {
                    None
                };
                if let Some(req) = taken_req {
                    let valid = coord.is_generation_valid(
                        req.consumer,
                        PageDirection::Older,
                        req.generation,
                    );
                    coord.remove_request_tracking(
                        req.consumer,
                        PageDirection::Older,
                        req.generation,
                    );
                    (Some(req), valid, false)
                } else if coord.older_in_flight.is_none() && coord.older_pending_dispatch.is_none()
                {
                    let unsolicited = !coord.has_any_request();
                    (None, unsolicited, unsolicited)
                } else {
                    coord.last_page_event_isolated = true;
                    (None, false, false)
                }
            };

            let items_count = page.items.len();
            let has_more = page.has_more;
            let earliest_seq = page.earliest_seq;
            let latest_seq = page.latest_seq;
            let had_matched_req = matched_req.is_some();
            if let Some(req) = matched_req {
                if is_valid_gen {
                    match req.consumer {
                        PageConsumer::LibraryInspector => {
                            ui.transient.borrow_mut().library_inspector_page = Some(page);
                            dirty.workspace = true;
                            dirty.transient = true;
                            effects.push(EffectRequest::EmitPageOutcome(PageOutcomeNotice {
                                consumer: req.consumer,
                                host_id: req.host_id,
                                shared_workspace_id: None,
                                thread_id: req.thread_id,
                                direction: req.direction,
                                cursor_seq: req.cursor_seq,
                                generation: req.generation,
                                outcome: PageOutcomeKind::Landed {
                                    items_count,
                                    applied_count: items_count,
                                    has_more,
                                    earliest_seq,
                                    latest_seq,
                                },
                            }));
                        }
                        PageConsumer::Transcript => {
                            if is_older_page_monotonic_for_thread(ui, &tid, &page, Some(&req)) {
                                let prepended =
                                    ui.model.borrow_mut().apply_older_transcript_page(page);
                                if prepended > 0 {
                                    dirty.mark_thread_list_rebuild(Origin::Local, tid);
                                    dirty.prompt_rail = true;
                                }
                                effects.push(EffectRequest::EmitPageOutcome(PageOutcomeNotice {
                                    consumer: req.consumer,
                                    host_id: req.host_id,
                                    shared_workspace_id: None,
                                    thread_id: req.thread_id,
                                    direction: req.direction,
                                    cursor_seq: req.cursor_seq,
                                    generation: req.generation,
                                    outcome: PageOutcomeKind::Landed {
                                        items_count,
                                        applied_count: prepended,
                                        has_more,
                                        earliest_seq,
                                        latest_seq,
                                    },
                                }));
                            } else {
                                effects.push(EffectRequest::EmitPageOutcome(failed_page_outcome(
                                    &req,
                                    None,
                                    "分页回执与当前会话窗口不连续，已丢弃",
                                )));
                            }
                        }
                    }
                } else {
                    ui.page_coordinator.borrow_mut().last_page_event_isolated = true;
                    suppress_isolated_page_observer = true;
                    effects.push(EffectRequest::EmitPageOutcome(failed_page_outcome(
                        &req,
                        None,
                        "分页回执已过期，已丢弃",
                    )));
                }
            } else if unsolicited_fallback
                && is_older_page_monotonic_for_thread(ui, &tid, &page, None)
            {
                let prepended = ui.model.borrow_mut().apply_older_transcript_page(page);
                if prepended > 0 {
                    dirty.mark_thread_list_rebuild(Origin::Local, tid);
                    dirty.prompt_rail = true;
                }
            } else if !unsolicited_fallback {
                suppress_isolated_page_observer = true;
            }

            let next_queued = if had_matched_req {
                let mut coord = ui.page_coordinator.borrow_mut();
                let next =
                    if coord.older_in_flight.is_none() && coord.older_pending_dispatch.is_none() {
                        coord.take_next_queued(PageDirection::Older).map(|mut n| {
                            if n.consumer == PageConsumer::Transcript {
                                let cur_earliest = {
                                    let model = ui.model.borrow();
                                    model
                                        .threads
                                        .iter()
                                        .find(|t| t.id == n.thread_id)
                                        .or_else(|| {
                                            model
                                                .viewing_archived_thread
                                                .as_ref()
                                                .filter(|t| t.id == n.thread_id)
                                        })
                                        .and_then(|t| t.earliest_loaded_seq)
                                };
                                if let Some(e) = cur_earliest
                                    && n.cursor_seq < e
                                {
                                    n.cursor_seq = e;
                                }
                            }
                            n
                        })
                    } else {
                        None
                    };
                if let Some(ref n) = next {
                    coord.older_pending_dispatch = Some(n.clone());
                    *ui.active_page_request.borrow_mut() = Some(n.clone());
                } else {
                    *ui.active_page_request.borrow_mut() = coord
                        .older_in_flight
                        .clone()
                        .or_else(|| coord.older_pending_dispatch.clone())
                        .or_else(|| coord.newer_in_flight.clone())
                        .or_else(|| coord.newer_pending_dispatch.clone());
                }
                next
            } else {
                None
            };

            if let Some(next) = next_queued {
                let read_track = ReadTrackMeta::Page {
                    consumer: next.consumer,
                    direction: next.direction,
                    generation: next.generation,
                };
                effects.push(EffectRequest::DispatchTrackedRead {
                    command: Box::new(build_page_command(&next)),
                    read_track,
                });
            }
        }
        CoreEvent::NewerTranscriptPageLoaded(page) => {
            // R2-04: while post-Lagged FIFO snapshot fence or unconfirmed live-channel lag is
            // active, any arriving newer page (including reverse-overlapping cursors or empty
            // pages) cannot prove post-Lagged freshness — drop!
            {
                let mut coord = ui.page_coordinator.borrow_mut();
                if coord.is_read_isolated() {
                    coord.last_page_event_isolated = true;
                    return;
                }
            }
            let tid = page.thread_id.clone();
            let (matched_req, is_valid_gen, unsolicited_fallback) = {
                let mut coord = ui.page_coordinator.borrow_mut();
                let matches_newer = |req: &crate::store::ActivePageRequest| {
                    req.thread_id == tid && page.earliest_seq.is_none_or(|s| s > req.cursor_seq)
                };
                let taken_req = if coord.newer_in_flight.as_ref().is_some_and(matches_newer) {
                    coord.newer_in_flight.take()
                } else if coord.newer_in_flight.is_none()
                    && coord.newer_pending_dispatch.as_ref().is_some_and(|req| {
                        matches_newer(req)
                            && !has_queued_read_backpressure(
                                ui,
                                &ReadTrackMeta::Page {
                                    consumer: req.consumer,
                                    direction: PageDirection::Newer,
                                    generation: req.generation,
                                },
                            )
                    })
                {
                    coord.newer_pending_dispatch.take()
                } else {
                    None
                };
                if let Some(req) = taken_req {
                    let valid = coord.is_generation_valid(
                        req.consumer,
                        PageDirection::Newer,
                        req.generation,
                    );
                    coord.remove_request_tracking(
                        req.consumer,
                        PageDirection::Newer,
                        req.generation,
                    );
                    (Some(req), valid, false)
                } else if coord.newer_in_flight.is_none() && coord.newer_pending_dispatch.is_none()
                {
                    let unsolicited = !coord.has_any_request();
                    (None, unsolicited, unsolicited)
                } else {
                    coord.last_page_event_isolated = true;
                    (None, false, false)
                }
            };

            let items_count = page.items.len();
            let has_more = page.has_newer;
            let earliest_seq = page.earliest_seq;
            let latest_seq = page.latest_seq;
            let had_matched_req = matched_req.is_some();
            if let Some(req) = matched_req {
                if is_valid_gen {
                    match req.consumer {
                        PageConsumer::LibraryInspector => {
                            ui.transient.borrow_mut().library_inspector_page = Some(page);
                            dirty.workspace = true;
                            dirty.transient = true;
                            effects.push(EffectRequest::EmitPageOutcome(PageOutcomeNotice {
                                consumer: req.consumer,
                                host_id: req.host_id,
                                shared_workspace_id: None,
                                thread_id: req.thread_id,
                                direction: req.direction,
                                cursor_seq: req.cursor_seq,
                                generation: req.generation,
                                outcome: PageOutcomeKind::Landed {
                                    items_count,
                                    applied_count: items_count,
                                    has_more,
                                    earliest_seq,
                                    latest_seq,
                                },
                            }));
                        }
                        PageConsumer::Transcript => {
                            if is_newer_page_monotonic_for_thread(ui, &tid, &page, Some(&req)) {
                                let appended =
                                    ui.model.borrow_mut().apply_newer_transcript_page(page);
                                if appended > 0 {
                                    dirty.mark_thread_list_rebuild(Origin::Local, tid);
                                    dirty.prompt_rail = true;
                                }
                                effects.push(EffectRequest::EmitPageOutcome(PageOutcomeNotice {
                                    consumer: req.consumer,
                                    host_id: req.host_id,
                                    shared_workspace_id: None,
                                    thread_id: req.thread_id,
                                    direction: req.direction,
                                    cursor_seq: req.cursor_seq,
                                    generation: req.generation,
                                    outcome: PageOutcomeKind::Landed {
                                        items_count,
                                        applied_count: appended,
                                        has_more,
                                        earliest_seq,
                                        latest_seq,
                                    },
                                }));
                            } else {
                                effects.push(EffectRequest::EmitPageOutcome(failed_page_outcome(
                                    &req,
                                    None,
                                    "分页回执与当前会话窗口不连续，已丢弃",
                                )));
                            }
                        }
                    }
                } else {
                    ui.page_coordinator.borrow_mut().last_page_event_isolated = true;
                    suppress_isolated_page_observer = true;
                    effects.push(EffectRequest::EmitPageOutcome(failed_page_outcome(
                        &req,
                        None,
                        "分页回执已过期，已丢弃",
                    )));
                }
            } else if unsolicited_fallback
                && is_newer_page_monotonic_for_thread(ui, &tid, &page, None)
            {
                let appended = ui.model.borrow_mut().apply_newer_transcript_page(page);
                if appended > 0 {
                    dirty.mark_thread_list_rebuild(Origin::Local, tid);
                    dirty.prompt_rail = true;
                }
            } else if !unsolicited_fallback {
                suppress_isolated_page_observer = true;
            }

            let next_queued = if had_matched_req {
                let mut coord = ui.page_coordinator.borrow_mut();
                let next =
                    if coord.newer_in_flight.is_none() && coord.newer_pending_dispatch.is_none() {
                        coord.take_next_queued(PageDirection::Newer).map(|mut n| {
                            if n.consumer == PageConsumer::Transcript {
                                let cur_latest = {
                                    let model = ui.model.borrow();
                                    model
                                        .threads
                                        .iter()
                                        .find(|t| t.id == n.thread_id)
                                        .or_else(|| {
                                            model
                                                .viewing_archived_thread
                                                .as_ref()
                                                .filter(|t| t.id == n.thread_id)
                                        })
                                        .and_then(|t| t.latest_loaded_seq)
                                };
                                if let Some(l) = cur_latest
                                    && n.cursor_seq > l
                                {
                                    n.cursor_seq = l;
                                }
                            }
                            n
                        })
                    } else {
                        None
                    };
                if let Some(ref n) = next {
                    coord.newer_pending_dispatch = Some(n.clone());
                    *ui.active_page_request.borrow_mut() = Some(n.clone());
                } else {
                    *ui.active_page_request.borrow_mut() = coord
                        .newer_in_flight
                        .clone()
                        .or_else(|| coord.newer_pending_dispatch.clone())
                        .or_else(|| coord.older_in_flight.clone())
                        .or_else(|| coord.older_pending_dispatch.clone());
                }
                next
            } else {
                None
            };

            if let Some(next) = next_queued {
                let read_track = ReadTrackMeta::Page {
                    consumer: next.consumer,
                    direction: next.direction,
                    generation: next.generation,
                };
                effects.push(EffectRequest::DispatchTrackedRead {
                    command: Box::new(build_page_command(&next)),
                    read_track,
                });
            }
        }
        CoreEvent::ThreadPromptAnchorsLoaded { thread_id, anchors } => {
            ui.model
                .borrow_mut()
                .apply_thread_prompt_anchors(thread_id, anchors);
            dirty.prompt_rail = true;
        }
        CoreEvent::PayloadChunkLoaded(slice) => {
            let tid = slice.thread_id.clone();
            let item_id = slice.item_id.clone();
            if ui.model.borrow_mut().apply_payload_slice(slice).is_some() {
                dirty.mark_row_meta(RowKey::local(tid, item_id));
            }
        }
        CoreEvent::DraftSaved {
            draft_key,
            version,
            applied,
            ..
        } => {
            // F2 & F3: record authoritative persistence watermark & wake graceful-exit waiters.
            ui.record_draft_saved(&draft_key, version, applied);
            dirty.draft_save_ack = true;
            dirty.composer = true;
        }
        CoreEvent::ThreadConfigUpdated {
            thread_id,
            model_id,
            thinking_level,
        } => {
            ui.model
                .borrow_mut()
                .apply_thread_config_updated(&thread_id, model_id, thinking_level);
            dirty.composer = true;
        }
        CoreEvent::NativeSessionUpdated {
            thread_id,
            native_session_id,
        } => {
            ui.model
                .borrow_mut()
                .apply_native_session_updated(&thread_id, native_session_id);
            dirty.workspace = true;
        }
        CoreEvent::NativeSessionFileUpdated {
            thread_id,
            native_session_file,
        } => {
            ui.model
                .borrow_mut()
                .apply_native_session_file_updated(&thread_id, native_session_file);
            dirty.workspace = true;
        }
        CoreEvent::ThreadTitleUpdated { thread_id, title } => {
            ui.model
                .borrow_mut()
                .apply_thread_title_updated(&thread_id, title);
            dirty.sidebar = true;
            dirty.session_tabs = true;
            dirty.settings = true;
        }
        CoreEvent::SessionModeUpdated { thread_id, mode_id } => {
            if ui
                .model
                .borrow_mut()
                .apply_session_mode_updated(&thread_id, mode_id)
            {
                dirty.composer = true;
            }
        }
        CoreEvent::AgyModesLoaded { modes } => {
            if ui.model.borrow_mut().apply_agy_modes_loaded(modes) {
                dirty.composer = true;
            }
        }
        CoreEvent::PromptSubmitted {
            thread,
            user_item,
            created_new_thread,
            origin,
        } => {
            let tid = thread.id.clone();

            // R2-03: non-User background submissions (`SubmitOrigin::Delegation` / `WatchWake`)
            // MUST NEVER consume local `pending_thread_create`, NEVER mutate `latest_selection`,
            // recovery target, or active session tab, and NEVER evict active thread caches!
            if !origin.is_user() {
                let outcome = ui.model.borrow_mut().apply_prompt_submitted(
                    thread,
                    user_item,
                    created_new_thread,
                    &origin,
                );
                if !created_new_thread && outcome.appended_index.is_some() {
                    dirty.mark_thread_list_rebuild(Origin::Local, tid);
                }
                dirty.sidebar = true;
            } else {
                let origin_key_ver = origin.user_draft_key_and_version();
                let is_queued_origin = origin_key_ver
                    .is_some_and(|(key, _)| key.starts_with(QUEUED_SUBMIT_ORIGIN_PREFIX));
                let (pending, reconciled_expired) = if created_new_thread {
                    let mut slot = ui.pending_thread_create.borrow_mut();
                    let matches_accepted = slot.as_ref().is_some_and(|p| {
                        p.origin == PendingCreateOrigin::Local
                            && p.is_accepted()
                            && origin_key_ver.is_some_and(|(dk, ver)| {
                                p.origin_draft_key == dk && p.draft_version == ver
                            })
                    });
                    if matches_accepted {
                        (slot.take(), false)
                    } else {
                        let matches_expired = slot.as_ref().is_some_and(|p| {
                            p.origin == PendingCreateOrigin::Local
                                && p.is_expired_awaiting_verification()
                                && origin_key_ver.is_some_and(|(dk, ver)| {
                                    p.origin_draft_key == dk && p.draft_version == ver
                                })
                        });
                        if matches_expired {
                            let _ = slot.take();
                            (None, true)
                        } else {
                            (None, false)
                        }
                    }
                } else {
                    (None, false)
                };

                // R2-03: a local `PromptSubmitted { created_new_thread: true }` WITHOUT a matching
                // `AcceptedAwaitingReply` local pending create (including `None`,
                // `ExpiredAwaitingVerification`, or key/version mismatch — even while viewing
                // blank local `NewThread`) MUST strictly take the background summary path:
                // NEVER activate/steal focus, NEVER clear current draft, NEVER evict active thread!
                let unmatched_local_create = created_new_thread && pending.is_none();
                let switched_away_on_create = created_new_thread
                    && !unmatched_local_create
                    && match ui.latest_selection.borrow().as_ref() {
                        Some(LatestSelectionTarget::Thread {
                            host_id, thread_id, ..
                        }) => !(host_id.is_none() && thread_id == &tid),
                        Some(LatestSelectionTarget::NewThread {
                            generation,
                            host_id,
                            ..
                        }) => {
                            host_id.is_some()
                                || pending
                                    .as_ref()
                                    .is_some_and(|p| *generation > p.selection_gen)
                        }
                        None => {
                            let model = ui.model.borrow();
                            model.active_remote_thread.is_some()
                                || model
                                    .active_thread_id
                                    .as_deref()
                                    .is_some_and(|active| active != tid.as_str())
                        }
                    };

                if unmatched_local_create {
                    let mut model = ui.model.borrow_mut();
                    let background_origin = SubmitOrigin::Delegation {
                        request_id: String::new(),
                        parent_thread_id: String::new(),
                    };
                    let _ = model.apply_prompt_submitted(
                        thread,
                        user_item,
                        created_new_thread,
                        &background_origin,
                    );
                    if reconciled_expired {
                        {
                            let mut tr = ui.transient.borrow_mut();
                            tr.last_submit_rejection = None;
                            tr.remote_create_verification_notice = None;
                        }
                        dirty.composer = true;
                        dirty.transient = true;
                    }
                    dirty.sidebar = true;
                } else if switched_away_on_create {
                    // R2-03: user switched to another session B while first local prompt was
                    // creating thread A. NEVER call the active-evicting User path on `model`
                    // (which would evict B's transcript, active_thread_item_seqs, filter, and
                    // focus!). Clear A's original draft ONLY if version matches, then register
                    // A's sidebar summary via Core's non-evicting background path.
                    let mut model = ui.model.borrow_mut();
                    if !is_queued_origin && let Some((dk, ver)) = origin_key_ver {
                        let owner = (!dk.is_empty()).then_some(dk);
                        if model.clear_draft_if_version_matches(owner, ver) {
                            ui.record_draft_saved(dk, ver, true);
                        }
                    }
                    let background_origin = SubmitOrigin::Delegation {
                        request_id: String::new(),
                        parent_thread_id: String::new(),
                    };
                    let _ = model.apply_prompt_submitted(
                        thread,
                        user_item,
                        created_new_thread,
                        &background_origin,
                    );
                    dirty.sidebar = true;
                    dirty.composer = true;
                } else {
                    let outcome = ui.model.borrow_mut().apply_prompt_submitted(
                        thread,
                        user_item,
                        created_new_thread,
                        &origin,
                    );
                    if !is_queued_origin
                        && outcome.cleared_matching_draft
                        && let Some((dk, ver)) = origin_key_ver
                    {
                        ui.record_draft_saved(dk, ver, true);
                    }
                    if created_new_thread {
                        // R2-03: transition `latest_selection` from `NewThread` -> real local
                        // `Thread` so subsequent `ThreadTailPageLoaded` for `tid` is accepted!
                        let next_gen = ui.next_request_generation();
                        *ui.latest_selection.borrow_mut() = Some(LatestSelectionTarget::Thread {
                            host_id: None,
                            shared_workspace_id: None,
                            thread_id: tid.clone(),
                            target_local_seq: None,
                            generation: next_gen,
                        });
                        ui.clear_reopening_remote_without_selection();
                        ui.notify_recovery_target(Some(tid.clone()), None, None);
                        let pref_key = local_thread_pref_key(&tid);
                        if !ui.open_and_activate_session_tab(pref_key) {
                            ui.set_session_tab_active_authoritative(None);
                        }
                    }
                    dirty.mark_thread_list_rebuild(Origin::Local, tid);
                    dirty.sidebar = true;
                    dirty.session_tabs = true;
                    dirty.composer = true;
                    dirty.prompt_rail = true;
                    dirty.active_thread_changed = true;
                }
            }
        }
        CoreEvent::TurnStopped {
            updated_thread,
            notice_item,
            ..
        } => {
            let tid = updated_thread.id.clone();
            let next_state = updated_thread.state.clone();
            let prev_state = ui
                .model
                .borrow()
                .threads
                .iter()
                .find(|t| t.id == tid)
                .map(|t| t.state.clone())
                .unwrap_or(workbench_core::model::ThreadRunState::Idle);
            let transition = ThreadTransitionRecord {
                host_id: None,
                thread_id: tid.clone(),
                prev_running: prev_state.is_running(),
                prev_state,
                next_state,
                was_user_stop: true,
            };
            ui.record_thread_transition(transition.clone());
            emitted_transition = Some(transition);
            // F5: resolve real transcript item_id for every interrupted tool row and bump meta_rev.
            let interrupted_item_ids: Vec<String> = {
                let mut model = ui.model.borrow_mut();
                let res = model.apply_turn_stopped(updated_thread, notice_item);
                match res {
                    Some((_notice_idx, tool_indices)) => model
                        .threads
                        .iter()
                        .find(|t| t.id == tid)
                        .map(|t| {
                            tool_indices
                                .into_iter()
                                .filter_map(|idx| t.transcript.get(idx).map(|i| i.id().to_owned()))
                                .collect()
                        })
                        .unwrap_or_default(),
                    None => Vec::new(),
                }
            };
            for item_id in interrupted_item_ids {
                dirty.mark_row_meta(RowKey::local(tid.clone(), item_id));
            }
            dirty.mark_thread_list_rebuild(Origin::Local, tid);
            dirty.sidebar = true;
            dirty.composer = true;
            dirty.prompt_rail = true;
            dirty.transient = true;
        }
        CoreEvent::InteractionRequested {
            updated_thread,
            item,
        } => {
            let tid = updated_thread.id.clone();
            let item_id = item.item.id().to_owned();
            let res = ui
                .model
                .borrow_mut()
                .apply_interaction_requested(updated_thread, item);
            match res {
                Some(StreamApplyResult::UpdatedExisting { .. }) => {
                    dirty.mark_row_meta(RowKey::local(tid, item_id));
                }
                Some(StreamApplyResult::AppendedNew { .. }) => {
                    dirty.mark_thread_list_rebuild(Origin::Local, tid);
                }
                None => {}
            }
            dirty.sidebar = true;
            dirty.workspace = true;
        }
        CoreEvent::InteractionResolved {
            updated_thread,
            interaction_id,
            resolution,
        } => {
            let tid = updated_thread.id.clone();
            // F5: use the returned transcript index to look up the REAL transcript `item.id()`
            // (NEVER `interaction_id`) and precisely bump that row's `meta_rev` without touching keys.
            let real_item_id: Option<String> = {
                let mut model = ui.model.borrow_mut();
                let row_idx =
                    model.apply_interaction_resolved(updated_thread, &interaction_id, resolution);
                row_idx.and_then(|idx| {
                    model
                        .threads
                        .iter()
                        .find(|t| t.id == tid)
                        .or_else(|| {
                            model
                                .viewing_archived_thread
                                .as_ref()
                                .filter(|t| t.id == tid)
                        })
                        .and_then(|t| t.transcript.get(idx))
                        .map(|item| item.id().to_owned())
                })
            };
            if let Some(item_id) = real_item_id {
                dirty.mark_row_meta(RowKey::local(tid.clone(), item_id));
            }
            if ui.clear_interaction_submissions_matching(None, None, &tid, &interaction_id) > 0 {
                dirty.transient = true;
            }
            dirty.sidebar = true;
            dirty.workspace = true;
        }
        CoreEvent::TurnChangesUpdated { thread_id, changes } => {
            let viewing_diff = matches!(
                ui.signals.right_panel_route.get_untracked(),
                crate::contracts::RightPanelRoute::Review(crate::contracts::ReviewSubTab::Diff)
            ) && ui.signals.right_panel_open.get_untracked();
            if ui
                .model
                .borrow_mut()
                .apply_turn_changes_updated(&thread_id, changes, viewing_diff)
            {
                dirty.workspace = true;
                dirty.sidebar = true;
            }
        }
        CoreEvent::TranscriptItemAppended { thread_id, item }
        | CoreEvent::TranscriptItemUpserted { thread_id, item } => {
            let item_id = item.item.id().to_owned();
            let res = ui
                .model
                .borrow_mut()
                .apply_transcript_item_upserted(&thread_id, item);
            match res {
                Some(StreamApplyResult::UpdatedExisting { .. }) => {
                    dirty.mark_row_content(RowKey::local(thread_id.clone(), item_id.clone()));
                    dirty.mark_row_meta(RowKey::local(thread_id, item_id));
                }
                Some(StreamApplyResult::AppendedNew { .. }) => {
                    dirty.mark_thread_list_rebuild(Origin::Local, thread_id);
                    dirty.prompt_rail = true;
                }
                None => {}
            }
        }
        CoreEvent::StreamTextDelta {
            thread_id,
            item_id,
            delta,
        } => {
            let flush = LocalStreamFlush {
                thread_id,
                item_id,
                kind: StreamDeltaKind::AssistantText,
                delta,
                merged_chunks: 1,
                min_seq: 0,
                max_seq: 0,
                first_received_at: None,
            };
            let _ = apply_local_stream_flush(ui, &flush, dirty);
        }
        CoreEvent::ReasoningDelta {
            thread_id,
            item_id,
            delta,
            is_summary,
        } => {
            let flush = LocalStreamFlush {
                thread_id,
                item_id,
                kind: if is_summary {
                    StreamDeltaKind::ReasoningSummary
                } else {
                    StreamDeltaKind::ReasoningDetail
                },
                delta,
                merged_chunks: 1,
                min_seq: 0,
                max_seq: 0,
                first_received_at: None,
            };
            let _ = apply_local_stream_flush(ui, &flush, dirty);
        }
        CoreEvent::ToolOutputDelta {
            thread_id,
            item_id,
            delta,
        } => {
            let flush = LocalStreamFlush {
                thread_id,
                item_id,
                kind: StreamDeltaKind::ToolOutput,
                delta,
                merged_chunks: 1,
                min_seq: 0,
                max_seq: 0,
                first_received_at: None,
            };
            let _ = apply_local_stream_flush(ui, &flush, dirty);
        }
        CoreEvent::PayloadBlobStored { meta } => {
            ui.model
                .borrow_mut()
                .payload_blob_metas
                .insert(meta.item_id.clone(), meta);
            dirty.workspace = true;
        }
        CoreEvent::ModelsLoaded { harness, models } => {
            ui.model.borrow_mut().apply_models_loaded(harness, models);
            dirty.composer = true;
            dirty.settings = true;
        }
        CoreEvent::ThinkingLevelsLoaded { harness, levels } => {
            ui.model
                .borrow_mut()
                .apply_thinking_levels_loaded(harness, levels);
            dirty.composer = true;
            dirty.settings = true;
        }
        CoreEvent::MemoryTelemetryUpdated(telemetry) => {
            let digest = {
                let mut model = ui.model.borrow_mut();
                model.apply_memory_telemetry(&telemetry);
                let summary_label = model
                    .memory_readings
                    .tree_current_kib
                    .or(model.memory_readings.app_private_ws_kib)
                    .map(|kib| format!("{:.0} MB", kib as f64 / 1024.0));
                MonitorDisplayDigest {
                    tree_current_kib: model.memory_readings.tree_current_kib,
                    app_private_ws_kib: model.memory_readings.app_private_ws_kib,
                    summary_label,
                    reclaim_running: model.process_reclaim.process_running,
                    reclaim_alive_children: model.process_reclaim.alive_child_processes,
                    reclaim_message: model.process_reclaim.message.clone(),
                }
            };
            // F6: only mark monitor/settings/topbar dirty when the displayed digest actually changed.
            let changed = {
                let mut last = ui.last_monitor_digest.borrow_mut();
                if last.as_ref() == Some(&digest) {
                    false
                } else {
                    *last = Some(digest.clone());
                    true
                }
            };
            if changed {
                if ui.signals.memory_summary_label.get_untracked() != digest.summary_label {
                    ui.signals.memory_summary_label.set(digest.summary_label);
                }
                dirty.monitor = true;
                dirty.settings = true;
            }
        }
        CoreEvent::ProcessReclaimUpdated(report) => {
            let next_running = report.process_running;
            let next_children = report.alive_child_processes;
            let next_msg = report.message.clone();
            ui.model.borrow_mut().apply_process_reclaim_updated(report);
            let changed = {
                let mut last = ui.last_monitor_digest.borrow_mut();
                match last.as_mut() {
                    Some(prev)
                        if prev.reclaim_running == next_running
                            && prev.reclaim_alive_children == next_children
                            && prev.reclaim_message == next_msg =>
                    {
                        false
                    }
                    Some(prev) => {
                        prev.reclaim_running = next_running;
                        prev.reclaim_alive_children = next_children;
                        prev.reclaim_message = next_msg;
                        true
                    }
                    None => {
                        *last = Some(MonitorDisplayDigest {
                            tree_current_kib: None,
                            app_private_ws_kib: None,
                            summary_label: None,
                            reclaim_running: next_running,
                            reclaim_alive_children: next_children,
                            reclaim_message: next_msg,
                        });
                        true
                    }
                }
            };
            if changed {
                dirty.monitor = true;
                dirty.settings = true;
            }
        }
        CoreEvent::AgyBackgroundStatusUpdated { thread_id, status } => {
            ui.model
                .borrow_mut()
                .apply_agy_background_status_updated(thread_id, status);
            dirty.workspace = true;
            dirty.sidebar = true;
        }
        CoreEvent::AgyPlanUpdated { thread_id, plan } => {
            if ui
                .model
                .borrow_mut()
                .apply_agy_plan_updated(thread_id, plan)
            {
                dirty.composer = true;
                dirty.workspace = true;
            }
        }
        CoreEvent::AgyCommandsUpdated {
            workspace_id,
            thread_id,
            commands,
        } => {
            ui.model
                .borrow_mut()
                .apply_agy_commands_updated(workspace_id, thread_id, commands);
            dirty.composer = true;
        }
        CoreEvent::SlashTemplatesUpdated { templates } => {
            ui.model.borrow_mut().set_slash_templates(templates);
            dirty.composer = true;
            dirty.settings = true;
        }
        CoreEvent::HarnessDefaultsUpdated { defaults } => {
            ui.model
                .borrow_mut()
                .apply_harness_defaults_updated(defaults);
            dirty.composer = true;
            dirty.settings = true;
        }
        CoreEvent::MentionPinnedMessagesLoaded { messages, .. } => {
            ui.model
                .borrow_mut()
                .apply_mention_pinned_messages_loaded(messages);
            dirty.composer = true;
        }
        CoreEvent::DisconnectCheckPending {
            thread_id,
            native_session_id,
            prompt_text,
            expected_turn_id,
            reason,
        } => {
            ui.model.borrow_mut().set_disconnect_banner(
                thread_id,
                DisconnectBannerState::PendingCheck {
                    native_session_id,
                    prompt_text,
                    expected_turn_id,
                    reason,
                },
            );
            dirty.composer = true;
        }
        CoreEvent::DisconnectRetryPrompt {
            thread_id,
            prompt_text,
            reason,
        } => {
            ui.model.borrow_mut().set_disconnect_banner(
                thread_id,
                DisconnectBannerState::RetryPrompt {
                    prompt_text,
                    reason,
                },
            );
            dirty.composer = true;
        }
        CoreEvent::DisconnectRecoveryResolved {
            thread_id, message, ..
        } => {
            ui.model.borrow_mut().clear_disconnect_banner(&thread_id);
            dirty.composer = true;
            if !message.trim().is_empty() {
                effects.push(EffectRequest::ShowToast {
                    tone: ToastTone::Info,
                    message,
                    dedup_key: Some(format!("disconnect-recovery:{thread_id}")),
                });
            }
        }
        CoreEvent::ThreadStateUpdated {
            thread_id,
            state,
            turn_metrics,
        } => {
            let (is_active, prev_state, was_user_stop) = {
                let model = ui.model.borrow();
                let active = model.active_thread_id.as_deref() == Some(thread_id.as_str());
                let prev = model
                    .threads
                    .iter()
                    .find(|t| t.id == thread_id)
                    .map(|t| t.state.clone())
                    .unwrap_or(workbench_core::model::ThreadRunState::Idle);
                let stopped = model.stopped_thread_ids.contains(&thread_id);
                (active, prev, stopped)
            };
            let prev_running = prev_state.is_running();
            let terminal_outcome = if prev_running {
                match &state {
                    workbench_core::model::ThreadRunState::Completed => Some(TurnOutcome::Done),
                    workbench_core::model::ThreadRunState::Idle if !was_user_stop => {
                        Some(TurnOutcome::Failed)
                    }
                    _ => None,
                }
            } else {
                None
            };
            // F2 / Prep-A: preserve per-event pre/post state & `was_user_stop` without overwriting
            // earlier transitions in the same batch!
            let transition = ThreadTransitionRecord {
                host_id: None,
                thread_id: thread_id.clone(),
                prev_running,
                prev_state,
                next_state: state.clone(),
                was_user_stop,
            };
            ui.record_thread_transition(transition.clone());
            emitted_transition = Some(transition);
            ui.model
                .borrow_mut()
                .apply_thread_state_updated(&thread_id, state, turn_metrics);
            if !is_active && let Some(outcome) = terminal_outcome {
                let key = local_thread_pref_key(&thread_id);
                let _ = set_thread_unread_preference(key, outcome);
                let _ = ui.sync_preferences_from_authoritative();
            }
            dirty.sidebar = true;
            dirty.session_tabs = true;
            dirty.composer = true;
            dirty.transient = true;
        }
        CoreEvent::TurnMetricsUpdated {
            thread_id,
            turn_metrics,
        } => {
            ui.model
                .borrow_mut()
                .apply_turn_metrics_updated(&thread_id, turn_metrics);
            dirty.composer = true;
            dirty.usage = true;
        }
        CoreEvent::ThreadUsageUpdated { thread_id, usage } => {
            ui.model
                .borrow_mut()
                .apply_thread_usage_updated(&thread_id, usage);
            dirty.usage = true;
            dirty.composer = true;
            dirty.workspace = true;
        }
        CoreEvent::AgyQuotaUpdated {
            quota,
            refreshing,
            error,
        } => {
            ui.model
                .borrow_mut()
                .apply_agy_quota_updated(quota, refreshing, error);
            dirty.usage = true;
            dirty.composer = true;
            dirty.settings = true;
        }
        CoreEvent::ThreadReferenceExcerptReady(excerpt) => {
            ui.transient.borrow_mut().last_reference_excerpt = Some(excerpt);
            dirty.composer = true;
            dirty.transient = true;
        }
        CoreEvent::BackgroundHostModeChanged { enabled } => {
            ui.model.borrow_mut().set_background_host_mode(enabled);
            // F1: update signal only; App root reactive effect owns `set_tray` & `set_quit_mode`.
            ui.signals.background_host_mode.set(enabled);
            dirty.settings = true;
        }
        CoreEvent::LongSessionPolicyUpdated(policy) => {
            ui.model
                .borrow_mut()
                .apply_long_session_policy_updated(policy);
            dirty.composer = true;
            dirty.settings = true;
        }
        CoreEvent::ThreadLongSessionEnabledUpdated { thread_id, enabled } => {
            ui.model
                .borrow_mut()
                .apply_thread_long_session_enabled(thread_id, enabled);
            dirty.composer = true;
        }
        CoreEvent::LongSessionPhaseUpdated {
            thread_id, phase, ..
        } => {
            ui.model
                .borrow_mut()
                .apply_long_session_phase_updated(thread_id, phase);
            dirty.composer = true;
        }
        CoreEvent::LocalHostIdentityLoaded(identity) => {
            ui.model.borrow_mut().set_local_host_identity(identity);
            dirty.peers = true;
            dirty.settings = true;
        }
        CoreEvent::PairingCodeGenerated(code) => {
            ui.transient.borrow_mut().last_pairing_code = Some(code);
            dirty.peers = true;
            dirty.settings = true;
            dirty.transient = true;
        }
        CoreEvent::PermissionedPairingCodeGenerated {
            invite_id,
            code,
            expires_at_ms,
            grant_digest,
        } => {
            ui.transient.borrow_mut().last_permissioned_pairing_code =
                Some(PermissionedPairingCodePayload {
                    invite_id,
                    code,
                    expires_at_ms,
                    grant_digest,
                });
            dirty.peers = true;
            dirty.settings = true;
            dirty.transient = true;
        }
        CoreEvent::PeerInviteCancelled {
            invite_id,
            cancelled,
        } => {
            ui.transient.borrow_mut().last_cancelled_invite = Some((invite_id, cancelled));
            dirty.peers = true;
            dirty.settings = true;
            dirty.transient = true;
        }
        CoreEvent::PeerGrantUpdated { grant } => {
            let mut tr = ui.transient.borrow_mut();
            if let Some(existing) = tr
                .peer_grants
                .iter_mut()
                .find(|g| g.peer_id == grant.peer_id)
            {
                *existing = grant;
            } else {
                tr.peer_grants.push(grant);
            }
            dirty.peers = true;
            dirty.settings = true;
            dirty.transient = true;
        }
        CoreEvent::PeerGrantRevoked { peer_id } => {
            ui.transient
                .borrow_mut()
                .peer_grants
                .retain(|g| g.peer_id != peer_id);
            dirty.peers = true;
            dirty.settings = true;
            dirty.transient = true;
        }
        CoreEvent::PeerGrantsLoaded { grants } => {
            ui.transient.borrow_mut().peer_grants = grants;
            dirty.peers = true;
            dirty.settings = true;
            dirty.transient = true;
        }
        CoreEvent::PeerPaired { peers, .. } => {
            ui.model.borrow_mut().set_paired_peers(peers);
            ui.paired_peers_authoritative.set(true);
            dirty.peers = true;
            dirty.sidebar = true;
            dirty.settings = true;
        }
        CoreEvent::PairedPeersLoaded(peers) => {
            ui.model.borrow_mut().set_paired_peers(peers);
            reconcile_authoritative_paired_peers(ui, dirty, effects);
            dirty.peers = true;
            dirty.sidebar = true;
            dirty.settings = true;
        }
        CoreEvent::PairedPeerRevocationUpdated {
            host_id,
            revoked,
            peers,
        } => {
            ui.paired_peers_authoritative.set(true);
            let mut revoked_hosts: Vec<String> = peers
                .iter()
                .filter(|p| p.revoked)
                .map(|p| p.host_id.clone())
                .collect();
            if revoked && !revoked_hosts.iter().any(|h| h == &host_id) {
                revoked_hosts.push(host_id);
            }
            let (prev_workspace, should_converge, revoked_active_remote, revoked_draft_remote) = {
                let model = ui.model.borrow();
                let is_revoked = |h: &str| revoked_hosts.iter().any(|rh| rh == h);
                let ws = model
                    .active_thread()
                    .map(|t| t.workspace_id.clone())
                    .unwrap_or_else(|| model.active_workspace_id.clone());
                let active_remote = model
                    .active_remote_thread
                    .as_ref()
                    .filter(|v| is_revoked(&v.host_id))
                    .map(|v| (v.host_id.clone(), v.summary.thread_id.clone()));
                let draft_remote = model
                    .remote_new_thread_draft
                    .as_ref()
                    .is_some_and(|d| is_revoked(&d.host_id));
                let latest_selection_validity =
                    ui.latest_selection.borrow().as_ref().map(|sel| match sel {
                        LatestSelectionTarget::Thread {
                            host_id: Some(h), ..
                        }
                        | LatestSelectionTarget::NewThread {
                            host_id: Some(h), ..
                        } => !is_revoked(h),
                        LatestSelectionTarget::Thread {
                            host_id: None,
                            thread_id,
                            ..
                        } => !model.is_thread_archived(thread_id),
                        LatestSelectionTarget::NewThread { host_id: None, .. } => true,
                    });
                let tab_revoked = ui
                    .session_tabs
                    .borrow()
                    .active_tab
                    .as_deref()
                    .and_then(|k| k.strip_prefix("remote:"))
                    .and_then(|rest| rest.split_once(':'))
                    .is_some_and(|(h, _)| is_revoked(h));
                let has_valid_model_active = model
                    .remote_new_thread_draft
                    .as_ref()
                    .is_some_and(|d| !is_revoked(&d.host_id))
                    || model
                        .active_remote_thread
                        .as_ref()
                        .is_some_and(|v| !is_revoked(&v.host_id))
                    || model.active_thread_id.is_some();
                let should_converge = match latest_selection_validity {
                    Some(true) => false,
                    Some(false) => true,
                    None => {
                        active_remote.is_some()
                            || draft_remote
                            || (tab_revoked && !has_valid_model_active)
                    }
                };
                (ws, should_converge, active_remote, draft_remote)
            };
            {
                let mut model = ui.model.borrow_mut();
                model.set_paired_peers(peers);
                if model
                    .active_remote_thread
                    .as_ref()
                    .is_some_and(|v| revoked_hosts.iter().any(|h| h == &v.host_id))
                {
                    model.active_remote_thread = None;
                }
                if model
                    .remote_new_thread_draft
                    .as_ref()
                    .is_some_and(|d| revoked_hosts.iter().any(|h| h == &d.host_id))
                {
                    model.remote_new_thread_draft = None;
                }
            }
            let cleared_active_remote = revoked_active_remote.is_some();
            if let Some((host, tid)) = revoked_active_remote {
                dirty.mark_dispose_thread(Origin::Remote { host }, tid);
                dirty.evict_non_resident_rows = true;
                dirty.workspace = true;
                dirty.composer = true;
                dirty.active_thread_changed = true;
            }
            if revoked_draft_remote {
                dirty.composer = true;
                dirty.workspace = true;
            }
            // R2-06: synchronously purge open tabs, closed undo stack, and remote open counts for
            // revoked hosts; preserve any valid in-flight `latest_selection` while clearing stale
            // remote views & stream scope!
            if !revoked_hosts.is_empty() {
                ui.clear_remote_opens_for_hosts(&revoked_hosts);
                for (req, sw_id) in
                    drain_remote_pages_for_hosts_and_prune_backpressure(ui, &revoked_hosts, false)
                {
                    effects.push(EffectRequest::EmitPageOutcome(failed_page_outcome(
                        &req,
                        sw_id,
                        "远端主机已吊销，历史分页已取消",
                    )));
                }
                prune_remote_page_effects(ui, effects);
                if ui.remove_remote_hosts_from_session_tabs_authoritative(&revoked_hosts) {
                    dirty.session_tabs = true;
                }
            }
            if cleared_active_remote || should_converge {
                effects.push(EffectRequest::ClearRemoteStreamScope);
            }
            if should_converge {
                converge_active_target_after_removal(
                    ui,
                    &prev_workspace,
                    &BTreeSet::new(),
                    &revoked_hosts,
                    dirty,
                    effects,
                );
            }
            let _ = super::dispatch::prune_invalid_navigation_backpressure(ui);
            dirty.peers = true;
            dirty.sidebar = true;
            dirty.settings = true;
        }
        CoreEvent::PairedPeerRemoved { host_id, peers } => {
            ui.paired_peers_authoritative.set(true);
            let (prev_workspace, should_converge, removed_active_remote, removed_draft_remote) = {
                let model = ui.model.borrow();
                let ws = model
                    .active_thread()
                    .map(|t| t.workspace_id.clone())
                    .unwrap_or_else(|| model.active_workspace_id.clone());
                let active_remote = model
                    .active_remote_thread
                    .as_ref()
                    .filter(|v| v.host_id == host_id)
                    .map(|v| v.summary.thread_id.clone());
                let draft_remote = model
                    .remote_new_thread_draft
                    .as_ref()
                    .is_some_and(|d| d.host_id == host_id);
                let latest_selection_validity =
                    ui.latest_selection.borrow().as_ref().map(|sel| match sel {
                        LatestSelectionTarget::Thread {
                            host_id: Some(h), ..
                        }
                        | LatestSelectionTarget::NewThread {
                            host_id: Some(h), ..
                        } => h != &host_id,
                        LatestSelectionTarget::Thread {
                            host_id: None,
                            thread_id,
                            ..
                        } => !model.is_thread_archived(thread_id),
                        LatestSelectionTarget::NewThread { host_id: None, .. } => true,
                    });
                let tab_removed = ui
                    .session_tabs
                    .borrow()
                    .active_tab
                    .as_deref()
                    .and_then(|k| k.strip_prefix("remote:"))
                    .and_then(|rest| rest.split_once(':'))
                    .is_some_and(|(h, _)| h == host_id.as_str());
                let has_valid_model_active = model
                    .remote_new_thread_draft
                    .as_ref()
                    .is_some_and(|d| d.host_id != host_id)
                    || model
                        .active_remote_thread
                        .as_ref()
                        .is_some_and(|v| v.host_id != host_id)
                    || model.active_thread_id.is_some();
                let should_converge = match latest_selection_validity {
                    Some(true) => false,
                    Some(false) => true,
                    None => {
                        active_remote.is_some()
                            || draft_remote
                            || (tab_removed && !has_valid_model_active)
                    }
                };
                (ws, should_converge, active_remote, draft_remote)
            };
            ui.model
                .borrow_mut()
                .apply_paired_peer_removed(&host_id, peers);
            let cleared_active_remote = removed_active_remote.is_some();
            if let Some(tid) = removed_active_remote {
                dirty.mark_dispose_thread(
                    Origin::Remote {
                        host: host_id.clone(),
                    },
                    tid,
                );
                dirty.workspace = true;
                dirty.composer = true;
            }
            if removed_draft_remote {
                dirty.composer = true;
                dirty.workspace = true;
            }
            let removed_hosts = [host_id.clone()];
            ui.clear_remote_opens_for_hosts(&removed_hosts);
            for (req, sw_id) in
                drain_remote_pages_for_hosts_and_prune_backpressure(ui, &removed_hosts, false)
            {
                effects.push(EffectRequest::EmitPageOutcome(failed_page_outcome(
                    &req,
                    sw_id,
                    "远端主机已移除，历史分页已取消",
                )));
            }
            prune_remote_page_effects(ui, effects);
            let _ = ui.remove_remote_hosts_from_session_tabs_authoritative(&removed_hosts);
            let prefix = format!("remote:{host_id}:");
            let _ = clear_unread_prefix_preference(&prefix);
            let _ = ui.sync_preferences_from_authoritative();
            if cleared_active_remote || should_converge {
                effects.push(EffectRequest::ClearRemoteStreamScope);
            }
            if should_converge {
                converge_active_target_after_removal(
                    ui,
                    &prev_workspace,
                    &BTreeSet::new(),
                    &removed_hosts,
                    dirty,
                    effects,
                );
            }
            let _ = super::dispatch::prune_invalid_navigation_backpressure(ui);
            dirty.evict_non_resident_rows = true;
            dirty.peers = true;
            dirty.sidebar = true;
            dirty.session_tabs = true;
            dirty.settings = true;
            dirty.active_thread_changed = true;
        }
        CoreEvent::ProjectWorktreePolicyUpdated { project, projects } => {
            let mut model = ui.model.borrow_mut();
            model.workspaces = projects;
            model.upsert_workspace_project(project);
            dirty.sidebar = true;
            dirty.settings = true;
        }
        CoreEvent::ThreadWorktreeUpdated {
            thread_id,
            worktree,
        } => {
            ui.model
                .borrow_mut()
                .set_thread_worktree(thread_id, worktree);
            dirty.workspace = true;
        }
        CoreEvent::SharedWorkspaceUpdated { workspaces, .. }
        | CoreEvent::SharedWorkspacesLoaded(workspaces) => {
            ui.model.borrow_mut().set_shared_workspaces(workspaces);
            dirty.peers = true;
            dirty.settings = true;
        }
        CoreEvent::PeerServerStarted { listen_addr, .. } => {
            ui.model
                .borrow_mut()
                .set_peer_server_listen_addr(Some(listen_addr));
            dirty.peers = true;
            dirty.settings = true;
        }
        CoreEvent::PeerRelayConfigUpdated { relay_url } => {
            ui.model.borrow_mut().set_peer_relay_url(relay_url);
            dirty.peers = true;
            dirty.settings = true;
        }
        CoreEvent::PeerRelayStatusUpdated {
            relay_url,
            connected,
            message,
        } => {
            let mut model = ui.model.borrow_mut();
            if relay_url.is_some() {
                model.peer_relay_url = relay_url;
            }
            model.peer_relay_connected = connected;
            model.peer_relay_status_message = Some(message);
            dirty.peers = true;
            dirty.settings = true;
        }
        CoreEvent::PeerTransportUpdated { host_id, transport } => {
            ui.model
                .borrow_mut()
                .set_peer_active_transport(&host_id, transport);
            dirty.peers = true;
            dirty.sidebar = true;
        }
        CoreEvent::RemoteHostThreadsLoaded(page) => {
            if !ui.is_remote_host_valid_for_open(&page.host_id) {
                return;
            }
            ui.model.borrow_mut().apply_remote_host_threads_loaded(page);
            // R2-03 (R5 §2.1): list snapshots / pagination pages can reveal previously unloaded
            // old threads (`U` on page 2 or after a search filter change) and therefore MUST NEVER
            // auto-clear `ExpiredAwaitingVerification` or auto-pop `unresolved_expired_remote_creates`.
            // Surface a non-destructive verification reminder only.
            if maybe_reconcile_expired_remote_create_from_model(ui) {
                dirty.composer = true;
                dirty.transient = true;
            }
            dirty.sidebar = true;
            dirty.peers = true;
        }
        CoreEvent::RemoteThreadOpened {
            host_id,
            thread,
            snapshot,
            pending_interactions,
            subscription_id,
        } => {
            // R2-06 / R-205i: re-verify authoritative peer validity BEFORE touching open
            // provenance, sidebar summaries, pending/unresolved creations, active view,
            // preferences, or remote stream binding so a late reply for an already-removed or
            // revoked host has zero business side effects.
            if !ui.is_remote_host_valid_for_open(&host_id) {
                ui.clear_remote_opens_for_hosts(std::slice::from_ref(&host_id));
                return;
            }
            let tid = thread.thread_id.clone();
            let sw_id = thread.shared_workspace_id.clone();

            // R2-03 / R2-P2-01 / R-205h R2: consume strictly ONE accepted remote-open count for
            // `(host, tid)` and also check `evicted_remote_open_keys` so even an evicted provenance
            // key remains conservatively `from_known_open = true`. Also record this stream in
            // `opened_unclosed_streams` so a post-open `RemoteThreadStream` error on `U1` never
            // consumes `U2`'s accepted open token (`R-205h P1`).
            let was_accepted_open = ui.consume_accepted_remote_open(&host_id, &tid);
            let was_evicted_open = ui.is_evicted_remote_open(&host_id, &tid);
            // C06: capture the event's authoritative `pending_interactions` and consume at most
            // one reconcile-open ticket uniformly across BOTH focused and background branches!
            let authoritative_pending = pending_interactions.clone();
            let confirmed_open_ticket = if was_accepted_open || was_evicted_open {
                ui.consume_remote_reconcile_open_ticket(&host_id, &tid)
            } else {
                None
            };
            ui.record_opened_remote_stream(host_id.clone(), tid.clone());
            ui.maybe_reset_remote_stream_mirror_uncertain();
            let explicitly_selected_remote = ui
                .latest_selection
                .borrow()
                .as_ref()
                .is_some_and(|sel| sel.matches_remote(&host_id, &tid));
            let from_known_open =
                explicitly_selected_remote || was_accepted_open || was_evicted_open;
            let currently_viewing_remote = ui.is_currently_viewing_remote_thread(&host_id, &tid);
            // I01 + J12: fresh `RemoteThreadOpened` replaces the remote window, so clear any
            // prior isolated history seq shield and consume the temporary cold-start reopen marker.
            ui.page_coordinator
                .borrow_mut()
                .clear_isolated_remote_history_seqs(&host_id, &tid);
            {
                let mut tr = ui.transient.borrow_mut();
                if tr
                    .reopening_active_remote_without_selection
                    .as_ref()
                    .is_some_and(|(h, t)| h == &host_id && t == &tid)
                {
                    tr.reopening_active_remote_without_selection = None;
                }
            }

            // R2-03: a reply from a known explicit/tab/recovery `OpenRemoteThread` MUST NEVER
            // clear `ExpiredAwaitingVerification`, pop `unresolved_expired_remote_creates`,
            // record `observed_tainted_remote_ids` / `reconciled_expired_remote_ids`, or claim
            // any pending remote creation. If the user already navigated away before the reply
            // arrived (`!currently_viewing_remote`), update sidebar summary ONLY!
            if from_known_open && !currently_viewing_remote {
                let mut model = ui.model.borrow_mut();
                let entry = model.remote_host_states.entry(host_id.clone()).or_default();
                if let Some(existing) = entry.threads.iter_mut().find(|t| t.thread_id == tid) {
                    *existing = thread;
                } else {
                    entry.threads.insert(0, thread);
                }
                dirty.sidebar = true;
            } else {
                // R2-03 (ExpiredAwaitingVerification reconciliation): a late `RemoteThreadOpened`
                // arriving on `(H, W)` for a non-preexisting thread while the slot is in
                // `ExpiredAwaitingVerification` (and NOT from a known open!) cannot prove
                // ownership -> reconcile and end `ExpiredAwaitingVerification`, update sidebar
                // summary ONLY, NEVER clear any draft (v2) or steal active view/selection!
                let reconciled_expired = if from_known_open {
                    false
                } else {
                    let mut slot = ui.pending_thread_create.borrow_mut();
                    let matches_expired = slot.as_ref().is_some_and(|p| {
                        p.origin == PendingCreateOrigin::Remote
                            && p.is_expired_awaiting_verification()
                            && p.host_id.as_deref() == Some(host_id.as_str())
                            && p.shared_workspace_id.as_deref().unwrap_or("") == sw_id.as_str()
                            && !p.preexisting_remote_thread_ids.contains(&tid)
                    });
                    if matches_expired {
                        let _ = slot.take();
                        true
                    } else {
                        false
                    }
                };
                if reconciled_expired {
                    ui.record_reconciled_expired_remote_id(&host_id, &sw_id, &tid);
                    let mut model = ui.model.borrow_mut();
                    let entry = model.remote_host_states.entry(host_id.clone()).or_default();
                    if let Some(existing) = entry.threads.iter_mut().find(|t| t.thread_id == tid) {
                        *existing = thread;
                    } else {
                        entry.threads.insert(0, thread);
                    }
                    {
                        let mut tr = ui.transient.borrow_mut();
                        tr.last_submit_rejection = None;
                        tr.remote_create_verification_notice = None;
                    }
                    dirty.sidebar = true;
                    dirty.composer = true;
                    dirty.transient = true;
                } else {
                    // R2-03 / R3-1 (exact conservation law for tainted & unresolved remote creates):
                    // 1. If `from_known_open` (`explicitly_selected_remote` here), NEVER `pop_front()`
                    //    from `unresolved_expired_remote_creates` and NEVER claim any pending create
                    //    — open the explicitly selected thread normally while preserving all queued
                    //    unresolved protections.
                    // 2. If `!from_known_open && is_preexisting_for_active_pending`, `tid` already
                    //    existed before active creation `Y` was submitted (so it provably cannot be
                    //    `Y`'s result): pop at most one matching unresolved entry without touching `Y`.
                    // 3. Otherwise (`!from_known_open && !is_preexisting_for_active_pending`):
                    //    - When an active `AcceptedAwaitingReply` remote creation `Y` exists on the
                    //      same `(H, W)` AND (`Y` is tainted or `unresolved[(H, W)]` is non-empty),
                    //      record `tid` in `Y.observed_tainted_remote_ids`,
                    //      `reconciled_expired_remote_ids`, and every queued unresolved entry's
                    //      `preexisting_remote_thread_ids`. Pop 1 unresolved entry ONLY when this
                    //      newly observed, not-yet-reconciled arrival brings
                    //      `Y.observed_tainted_remote_ids.len() >= 2`, and strictly suppress claim!
                    //    - When no active `AcceptedAwaitingReply` creation owns `(H, W)`, a
                    //      non-preexisting, not-yet-reconciled `tid` pops 1 unresolved entry,
                    //      records `reconciled`, and writes sidebar summary ONLY.
                    let is_preexisting_for_active_pending = ui
                        .pending_thread_create
                        .borrow()
                        .as_ref()
                        .is_some_and(|p| p.preexisting_remote_thread_ids.contains(&tid));
                    let active_pending_same_remote_target =
                        ui.pending_thread_create.borrow().as_ref().is_some_and(|p| {
                            p.origin == PendingCreateOrigin::Remote
                                && p.is_accepted()
                                && p.host_id.as_deref() == Some(host_id.as_str())
                                && p.shared_workspace_id.as_deref().unwrap_or("") == sw_id.as_str()
                        });

                    let suppress_tainted_claim = if from_known_open {
                        false
                    } else if is_preexisting_for_active_pending {
                        let already_reconciled =
                            ui.is_reconciled_expired_remote_id(&host_id, &sw_id, &tid);
                        let popped_pre_y = {
                            let mut unresolved = ui.unresolved_expired_remote_creates.borrow_mut();
                            let key = (host_id.clone(), sw_id.clone());
                            let front_matches = !already_reconciled
                                && unresolved.get(&key).and_then(|q| q.front()).is_some_and(
                                    |entry| !entry.preexisting_remote_thread_ids.contains(&tid),
                                );
                            if front_matches {
                                if let Some(q) = unresolved.get_mut(&key) {
                                    let _ = q.pop_front();
                                    if q.is_empty() {
                                        unresolved.remove(&key);
                                    }
                                }
                                true
                            } else {
                                false
                            }
                        };
                        if popped_pre_y {
                            ui.record_reconciled_expired_remote_id(&host_id, &sw_id, &tid);
                        }
                        false
                    } else if active_pending_same_remote_target {
                        let key = (host_id.clone(), sw_id.clone());
                        let has_unresolved_for_key = ui
                            .unresolved_expired_remote_creates
                            .borrow()
                            .get(&key)
                            .is_some_and(|q| !q.is_empty());
                        let active_pending_is_tainted =
                            ui.pending_thread_create.borrow().as_ref().is_some_and(|p| {
                                p.tainted_at_creation || !p.observed_tainted_remote_ids.is_empty()
                            });
                        if active_pending_is_tainted || has_unresolved_for_key {
                            let already_reconciled =
                                ui.is_reconciled_expired_remote_id(&host_id, &sw_id, &tid);
                            let (newly_observed, observed_count) = {
                                let mut slot = ui.pending_thread_create.borrow_mut();
                                if let Some(ref mut pending) = *slot
                                    && pending.origin == PendingCreateOrigin::Remote
                                    && pending.is_accepted()
                                    && pending.host_id.as_deref() == Some(host_id.as_str())
                                    && pending.shared_workspace_id.as_deref().unwrap_or("")
                                        == sw_id.as_str()
                                {
                                    let inserted = if already_reconciled {
                                        false
                                    } else {
                                        pending.observed_tainted_remote_ids.insert(tid.clone())
                                    };
                                    (inserted, pending.observed_tainted_remote_ids.len())
                                } else {
                                    (false, 0)
                                }
                            };
                            ui.record_reconciled_expired_remote_id(&host_id, &sw_id, &tid);
                            {
                                let mut unresolved =
                                    ui.unresolved_expired_remote_creates.borrow_mut();
                                if let Some(q) = unresolved.get_mut(&key) {
                                    for entry in q.iter_mut() {
                                        entry.preexisting_remote_thread_ids.insert(tid.clone());
                                    }
                                    if newly_observed && !already_reconciled && observed_count >= 2
                                    {
                                        let _ = q.pop_front();
                                        if q.is_empty() {
                                            unresolved.remove(&key);
                                        }
                                    }
                                }
                            }
                            true
                        } else {
                            false
                        }
                    } else {
                        let already_reconciled =
                            ui.is_reconciled_expired_remote_id(&host_id, &sw_id, &tid);
                        let popped_unresolved = {
                            let mut unresolved = ui.unresolved_expired_remote_creates.borrow_mut();
                            let key = (host_id.clone(), sw_id.clone());
                            let front_matches = !already_reconciled
                                && unresolved.get(&key).and_then(|q| q.front()).is_some_and(
                                    |entry| !entry.preexisting_remote_thread_ids.contains(&tid),
                                );
                            if front_matches {
                                if let Some(q) = unresolved.get_mut(&key) {
                                    let _ = q.pop_front();
                                    if q.is_empty() {
                                        unresolved.remove(&key);
                                    }
                                }
                                true
                            } else {
                                false
                            }
                        };
                        if popped_unresolved {
                            ui.record_reconciled_expired_remote_id(&host_id, &sw_id, &tid);
                        }
                        popped_unresolved
                    };

                    if suppress_tainted_claim {
                        let mut model = ui.model.borrow_mut();
                        let entry = model.remote_host_states.entry(host_id.clone()).or_default();
                        if let Some(existing) =
                            entry.threads.iter_mut().find(|t| t.thread_id == tid)
                        {
                            *existing = thread;
                        } else {
                            entry.threads.insert(0, thread);
                        }
                        dirty.sidebar = true;
                    } else {
                        // R2-03 / R2-P2-01 / R2-P2-02 / R2-P2-05: claim an in-flight
                        // `CreateRemoteThread` ONLY when `!from_known_open`, `(host_id,
                        // shared_workspace_id)` matches, `!p.tainted_at_creation`,
                        // `p.observed_tainted_remote_ids.is_empty()`, AND `tid` was NOT in the
                        // creation-time snapshot `preexisting_remote_thread_ids`.
                        let (matched_pending_create, released_switched_create) = if from_known_open
                        {
                            (None, None)
                        } else {
                            let mut slot = ui.pending_thread_create.borrow_mut();
                            let matches_target = slot.as_ref().is_some_and(|p| {
                                p.origin == PendingCreateOrigin::Remote
                                    && p.is_accepted()
                                    && !p.tainted_at_creation
                                    && p.observed_tainted_remote_ids.is_empty()
                                    && p.host_id.as_deref() == Some(host_id.as_str())
                                    && p.shared_workspace_id.as_deref().unwrap_or("")
                                        == sw_id.as_str()
                                    && !p.preexisting_remote_thread_ids.contains(&tid)
                            });
                            if matches_target {
                                let still_on_new_thread = {
                                    let p = slot.as_ref().expect("checked matches_target");
                                    ui.latest_selection.borrow().as_ref().is_none_or(|sel| {
                                        sel.is_new_thread_with_gen(p.selection_gen)
                                    })
                                };
                                if still_on_new_thread {
                                    (slot.take(), None)
                                } else {
                                    (None, slot.take())
                                }
                            } else {
                                (None, None)
                            }
                        };

                        let accept_active = if matched_pending_create.is_some() {
                            true
                        } else if released_switched_create.is_some() {
                            false
                        } else {
                            ui.latest_selection
                                .borrow()
                                .as_ref()
                                .is_none_or(|sel| sel.matches_remote(&host_id, &tid))
                        };

                        if !accept_active {
                            // Stale remote open OR remote create completed after user switched to
                            // thread B: update sidebar summary only, clear original draft only if
                            // version matches, NEVER steal active view or rebind remote stream!
                            let mut model = ui.model.borrow_mut();
                            let entry =
                                model.remote_host_states.entry(host_id.clone()).or_default();
                            if let Some(existing) =
                                entry.threads.iter_mut().find(|t| t.thread_id == tid)
                            {
                                *existing = thread;
                            } else {
                                entry.threads.insert(0, thread);
                            }
                            if let Some(ref p) = released_switched_create
                                && !p.is_queued_submit
                            {
                                let owner =
                                    (!p.draft_key.is_empty()).then_some(p.draft_key.as_str());
                                if model.clear_draft_if_version_matches(owner, p.draft_version) {
                                    ui.record_draft_saved(&p.draft_key, p.draft_version, true);
                                }
                            }
                            dirty.sidebar = true;
                        } else {
                            let origin = Origin::Remote {
                                host: host_id.clone(),
                            };
                            {
                                let mut model = ui.model.borrow_mut();
                                model.apply_remote_thread_opened_with_pending(
                                    host_id.clone(),
                                    thread,
                                    snapshot,
                                    pending_interactions,
                                    subscription_id,
                                );
                                if let Some(ref p) = matched_pending_create
                                    && !p.is_queued_submit
                                {
                                    let owner =
                                        (!p.draft_key.is_empty()).then_some(p.draft_key.as_str());
                                    if model.clear_draft_if_version_matches(owner, p.draft_version)
                                    {
                                        ui.record_draft_saved(&p.draft_key, p.draft_version, true);
                                    }
                                }
                            }
                            // C01 + G01: fresh remote view snapshot replaces the active remote window;
                            // drain all prior remote pagination waits and prune pending remote page effects.
                            for (req, sw_opt) in
                                drain_remote_pages_and_prune_backpressure(ui, None, true)
                            {
                                effects.push(EffectRequest::EmitPageOutcome(failed_page_outcome(
                                    &req,
                                    sw_opt,
                                    "远端会话视图已切换或重新打开，历史分页已取消",
                                )));
                            }
                            prune_remote_page_effects(ui, effects);
                            if matched_pending_create.is_some() {
                                // R2-03: transition `latest_selection` from remote `NewThread` -> concrete remote `Thread`!
                                let next_gen = ui.next_request_generation();
                                *ui.latest_selection.borrow_mut() =
                                    Some(LatestSelectionTarget::Thread {
                                        host_id: Some(host_id.clone()),
                                        shared_workspace_id: (!sw_id.is_empty())
                                            .then_some(sw_id.clone()),
                                        thread_id: tid.clone(),
                                        target_local_seq: None,
                                        generation: next_gen,
                                    });
                                ui.clear_reopening_remote_without_selection();
                                ui.notify_recovery_target(
                                    None,
                                    None,
                                    Some((
                                        host_id.clone(),
                                        tid.clone(),
                                        (!sw_id.is_empty()).then_some(sw_id.clone()),
                                    )),
                                );
                            }
                            let _ = ui.clear_thread_needs_page_reload(&origin, &tid);
                            let pref_key = remote_thread_pref_key(&host_id, &tid);
                            let _ = clear_thread_unread_preference(&pref_key);
                            // F6 / R2-06: single authoritative open + activate mutation; when 64-cap rejects
                            // the 65th tab, honestly set `session_tab_active` to `None`.
                            if !ui.open_and_activate_session_tab(pref_key) {
                                ui.set_session_tab_active_authoritative(None);
                            }
                            effects.push(EffectRequest::RebindRemoteStreamScope {
                                host_id: host_id.clone(),
                                thread_id: tid.clone(),
                            });
                            dirty.mark_thread_list_rebuild(origin.clone(), tid.clone());
                            dirty.mark_refresh_mounted_thread(origin, tid.clone());
                            dirty.evict_non_resident_rows = true;
                            dirty.sidebar = true;
                            dirty.session_tabs = true;
                            dirty.composer = true;
                            dirty.workspace = true;
                            dirty.prompt_rail = true;
                            dirty.active_thread_changed = true;
                        }
                    }
                }
            }
            // C06 + E06: uniformly reconcile this remote thread's interactions against the
            // authoritative `pending_interactions` snapshot carried by this `RemoteThreadOpened`
            // event (never unlocking still-pending items while unsettled writes remain on the wire).
            let sw_ref = (!sw_id.is_empty()).then_some(sw_id.as_str());
            if ui.reconcile_remote_thread_interactions_with_pending(
                &host_id,
                sw_ref,
                &tid,
                &authoritative_pending,
                confirmed_open_ticket,
            ) > 0
            {
                dirty.workspace = true;
                dirty.transient = true;
                if !ui.has_accepted_remote_interaction_in_flight(&host_id, &tid) {
                    effects.push(EffectRequest::PumpSerializedRemoteInteraction {
                        host_id: host_id.clone(),
                        thread_id: tid.clone(),
                    });
                }
            }
        }
        CoreEvent::RemoteThreadUpdated {
            host_id,
            thread_id,
            update,
            ..
        } => {
            // Prep-A / P2-04: capture remote pre-state before applying `ThreadStateUpdated` so
            // remote running -> completed transitions emit a `ThreadTransitionRecord` just like
            // local `ThreadStateUpdated` and `RemoteThreadStopped`.
            let remote_state_transition = if let RemoteThreadViewUpdate::ThreadStateUpdated {
                state: ref next_state,
                ..
            } = update
            {
                let prev_state = {
                    let model = ui.model.borrow();
                    model
                        .active_remote_thread
                        .as_ref()
                        .filter(|v| v.host_id == host_id && v.summary.thread_id == thread_id)
                        .map(|v| v.summary.state.clone())
                        .or_else(|| {
                            model
                                .remote_host_states
                                .get(&host_id)
                                .and_then(|st| st.threads.iter().find(|t| t.thread_id == thread_id))
                                .map(|t| t.state.clone())
                        })
                        .unwrap_or(workbench_core::model::ThreadRunState::Idle)
                };
                Some(ThreadTransitionRecord {
                    host_id: Some(host_id.clone()),
                    thread_id: thread_id.clone(),
                    prev_running: prev_state.is_running(),
                    prev_state,
                    next_state: next_state.clone(),
                    was_user_stop: false,
                })
            } else {
                None
            };
            let is_delta = matches!(
                update,
                RemoteThreadViewUpdate::StreamTextDelta { .. }
                    | RemoteThreadViewUpdate::ReasoningDelta { .. }
                    | RemoteThreadViewUpdate::ToolOutputDelta { .. }
            );
            let res = if is_delta {
                ui.model
                    .borrow_mut()
                    .apply_remote_thread_stream_delta(&host_id, &thread_id, &update)
            } else {
                ui.model
                    .borrow_mut()
                    .apply_remote_thread_updated(&host_id, &thread_id, &update)
            };
            if let Some(transition) = remote_state_transition {
                ui.record_thread_transition(transition.clone());
                emitted_transition = Some(transition);
                dirty.transient = true;
            }
            let origin = Origin::Remote {
                host: host_id.clone(),
            };
            match res {
                Some(StreamApplyResult::UpdatedExisting { index }) => {
                    // F5: resolve real transcript item_id from `index` when available (handles
                    // interaction/status updates where update payload lacks item_id directly).
                    let resolved_item_id = remote_update_item_id(&update)
                        .map(str::to_owned)
                        .or_else(|| {
                            ui.model
                                .borrow()
                                .active_remote_thread
                                .as_ref()
                                .filter(|v| {
                                    v.host_id == host_id && v.summary.thread_id == thread_id
                                })
                                .and_then(|v| v.thread.transcript.get(index))
                                .map(|item| item.id().to_owned())
                        });
                    if let Some(item_id) = resolved_item_id {
                        let key = RowKey::remote(host_id, thread_id, item_id);
                        dirty.mark_row_content(key.clone());
                        if !is_delta {
                            dirty.mark_row_meta(key);
                        }
                    }
                }
                Some(StreamApplyResult::AppendedNew { .. }) => {
                    dirty.mark_thread_list_rebuild(origin, thread_id);
                }
                None => {}
            }
            if !is_delta {
                dirty.sidebar = true;
                dirty.workspace = true;
            }
        }
        CoreEvent::RemoteThreadResynced {
            host_id,
            thread_id,
            items,
            thread,
            pending_interactions,
            reason,
            ..
        } => {
            let origin = Origin::Remote {
                host: host_id.clone(),
            };
            let remote_page_meta = match reason {
                RemoteResyncReason::OlderHistoryPage { has_more } => {
                    Some((PageDirection::Older, has_more))
                }
                RemoteResyncReason::NewerHistoryPage { has_more } => {
                    Some((PageDirection::Newer, has_more))
                }
                _ => None,
            };
            if let Some((dir, has_more)) = remote_page_meta {
                // I01: verify adjacency & cross-view gap isolation STRICTLY BEFORE mutating
                // `ui.model` so a late non-adjacent page (e.g. `1..=40, has_more=false` arriving
                // while waiting for `before_seq=121`) NEVER corrupts `earliest_loaded_seq` or
                // `has_older_history`, and shield isolated seqs out of subsequent cumulative replies!
                let (has_active_remote_view, ui_existing_seqs, prev_total) = {
                    let model = ui.model.borrow();
                    model
                        .active_remote_thread
                        .as_ref()
                        .filter(|v| v.host_id == host_id && v.summary.thread_id == thread_id)
                        .map(|v| {
                            (
                                true,
                                v.items_by_seq.keys().copied().collect::<BTreeSet<i64>>(),
                                v.thread.total_transcript_items,
                            )
                        })
                        .unwrap_or_else(|| (false, BTreeSet::new(), 0))
                };
                let before_len = ui_existing_seqs.len();
                let event_total = thread
                    .as_ref()
                    .map(|s| s.total_transcript_items)
                    .unwrap_or(0);
                let reported_total = prev_total.max(event_total).max(items.len());

                let (matched_remote, prune_confirm_bp, next_remote_cmd, effective_isolated) = {
                    let mut coord = ui.page_coordinator.borrow_mut();
                    let active_slot = coord
                        .peek_remote_in_flight(&host_id, &thread_id)
                        .cloned()
                        .map(|pair| (pair, false))
                        .or_else(|| {
                            coord
                                .peek_remote_disambiguating_pending(&host_id, &thread_id)
                                .cloned()
                                .map(|pair| (pair, true))
                        });
                    let current_isolated =
                        coord.isolated_remote_history_seqs_for(&host_id, &thread_id);
                    let adjacent_unblocked: BTreeSet<i64> = if let Some(((p_req, _), _)) =
                        active_slot.as_ref()
                        && p_req.direction == dir
                        && !current_isolated.is_empty()
                    {
                        let mut unblocked = BTreeSet::new();
                        match dir {
                            PageDirection::Older => {
                                let mut probe = p_req.cursor_seq.checked_sub(1);
                                while let Some(seq) = probe {
                                    if current_isolated.contains(&seq) {
                                        unblocked.insert(seq);
                                        probe = seq.checked_sub(1);
                                    } else {
                                        break;
                                    }
                                }
                            }
                            PageDirection::Newer => {
                                let mut probe = p_req.cursor_seq.checked_add(1);
                                while let Some(seq) = probe {
                                    if current_isolated.contains(&seq) {
                                        unblocked.insert(seq);
                                        probe = seq.checked_add(1);
                                    } else {
                                        break;
                                    }
                                }
                            }
                        }
                        unblocked
                    } else {
                        BTreeSet::new()
                    };
                    let effective_isolated: BTreeSet<i64> = current_isolated
                        .difference(&adjacent_unblocked)
                        .copied()
                        .collect();
                    let items_seq_set: BTreeSet<i64> = items.iter().map(|it| it.item_seq).collect();
                    let candidate_new: Vec<i64> = items_seq_set
                        .iter()
                        .copied()
                        .filter(|s| {
                            !ui_existing_seqs.contains(s) && !effective_isolated.contains(s)
                        })
                        .collect();

                    let (decision, prune_bp) = if let Some(((p_req, _), from_disambig_pending)) =
                        active_slot
                    {
                        if p_req.direction != dir {
                            // E02 + I01: opposite-direction history page can NEVER satisfy `p_req`.
                            coord.record_isolated_remote_history_seqs(
                                &host_id,
                                &thread_id,
                                &candidate_new,
                            );
                            if coord.abandoned_remote_count(&host_id, &thread_id) > 0 {
                                let _ =
                                    coord.consume_abandoned_remote_in_flight(&host_id, &thread_id);
                            } else if coord.remote_duplicate_twin_count(&host_id, &thread_id) > 0 {
                                let _ = coord.consume_remote_duplicate_twin(&host_id, &thread_id);
                            }
                            coord.last_page_event_isolated = true;
                            (None, None)
                        } else {
                            let has_abandoned =
                                coord.abandoned_remote_count(&host_id, &thread_id) > 0;
                            let has_twin =
                                coord.remote_duplicate_twin_count(&host_id, &thread_id) > 0;
                            // M01: include sequences newly landed into `ui.model` by a non-paginated
                            // `Reconnected`/`Lagged` snapshot while `p_req` was already active so a
                            // genuine page reply overlapping that prefilled contiguous range settles
                            // cleanly instead of being misclassified as `duplicate_noop`!
                            let slot_prefilled_hit: BTreeSet<i64> = coord
                                .remote_slot_prefilled_seqs_for(&host_id, &thread_id, &p_req)
                                .into_iter()
                                .filter(|s| items_seq_set.contains(s))
                                .collect();
                            let (
                                this_page_satisfies_cursor,
                                total_conservation_gap,
                                abandoned_boundary_gap,
                                duplicate_noop,
                            ) = match dir {
                                PageDirection::Older => {
                                    let new_below: Vec<i64> = candidate_new
                                        .iter()
                                        .copied()
                                        .filter(|&s| s < p_req.cursor_seq)
                                        .collect();
                                    let prefilled_below: BTreeSet<i64> = slot_prefilled_hit
                                        .iter()
                                        .copied()
                                        .filter(|&s| s < p_req.cursor_seq)
                                        .collect();
                                    let mut covered_below: BTreeSet<i64> =
                                        new_below.iter().copied().collect();
                                    covered_below.extend(prefilled_below.iter().copied());
                                    let top_gap =
                                        covered_below.iter().next_back().copied().is_some_and(
                                            |max_cov| max_cov.saturating_add(1) < p_req.cursor_seq,
                                        );
                                    let junction_gap = new_below
                                        .last()
                                        .copied()
                                        .zip(prefilled_below.iter().next().copied())
                                        .is_some_and(|(new_max, pre_min)| {
                                            new_max.saturating_add(1) < pre_min
                                        })
                                        || prefilled_below
                                            .iter()
                                            .next_back()
                                            .copied()
                                            .zip(new_below.first().copied())
                                            .is_some_and(|(pre_max, new_min)| {
                                                pre_max.saturating_add(1) < new_min
                                            });
                                    let has_boundary_gap =
                                        !covered_below.is_empty() && (top_gap || junction_gap);
                                    let satisfies = !has_more
                                        || covered_below
                                            .iter()
                                            .next()
                                            .is_some_and(|&s| s < p_req.cursor_seq);
                                    let total_gap = has_active_remote_view
                                        && !has_more
                                        && (has_boundary_gap
                                            || (new_below.is_empty()
                                                && (!effective_isolated.is_empty()
                                                    || has_abandoned
                                                    || has_twin)))
                                        && ui_existing_seqs.len().saturating_add(new_below.len())
                                            < reported_total;
                                    let abandoned_gap = has_active_remote_view
                                        && (has_abandoned || has_twin)
                                        && has_boundary_gap;
                                    let dup_noop = has_active_remote_view
                                        && covered_below.is_empty()
                                        && has_more;
                                    (satisfies, total_gap, abandoned_gap, dup_noop)
                                }
                                PageDirection::Newer => {
                                    let new_above: Vec<i64> = candidate_new
                                        .iter()
                                        .copied()
                                        .filter(|&s| s > p_req.cursor_seq)
                                        .collect();
                                    let prefilled_above: BTreeSet<i64> = slot_prefilled_hit
                                        .iter()
                                        .copied()
                                        .filter(|&s| s > p_req.cursor_seq)
                                        .collect();
                                    let mut covered_above: BTreeSet<i64> =
                                        new_above.iter().copied().collect();
                                    covered_above.extend(prefilled_above.iter().copied());
                                    let bottom_gap =
                                        covered_above.iter().next().copied().is_some_and(
                                            |min_cov| min_cov > p_req.cursor_seq.saturating_add(1),
                                        );
                                    let junction_gap = prefilled_above
                                        .iter()
                                        .next_back()
                                        .copied()
                                        .zip(new_above.first().copied())
                                        .is_some_and(|(pre_max, new_min)| {
                                            pre_max.saturating_add(1) < new_min
                                        })
                                        || new_above
                                            .last()
                                            .copied()
                                            .zip(prefilled_above.iter().next().copied())
                                            .is_some_and(|(new_max, pre_min)| {
                                                new_max.saturating_add(1) < pre_min
                                            });
                                    let has_boundary_gap =
                                        !covered_above.is_empty() && (bottom_gap || junction_gap);
                                    let satisfies = !has_more
                                        || covered_above
                                            .iter()
                                            .next_back()
                                            .is_some_and(|&s| s > p_req.cursor_seq);
                                    let total_gap = has_active_remote_view
                                        && !has_more
                                        && (has_boundary_gap
                                            || (new_above.is_empty()
                                                && (!effective_isolated.is_empty()
                                                    || has_abandoned
                                                    || has_twin)))
                                        && ui_existing_seqs.len().saturating_add(new_above.len())
                                            < reported_total;
                                    let abandoned_gap = has_active_remote_view
                                        && (has_abandoned || has_twin)
                                        && has_boundary_gap;
                                    let dup_noop = has_active_remote_view
                                        && covered_above.is_empty()
                                        && has_more;
                                    (satisfies, total_gap, abandoned_gap, dup_noop)
                                }
                            };
                            let should_isolate = total_conservation_gap
                                || abandoned_boundary_gap
                                || (!this_page_satisfies_cursor
                                    && (has_abandoned || has_twin || duplicate_noop));
                            if should_isolate {
                                coord.record_isolated_remote_history_seqs(
                                    &host_id,
                                    &thread_id,
                                    &candidate_new,
                                );
                                if has_twin && !total_conservation_gap && !abandoned_boundary_gap {
                                    let _ =
                                        coord.consume_remote_duplicate_twin(&host_id, &thread_id);
                                } else if has_abandoned {
                                    let _ = coord
                                        .consume_abandoned_remote_in_flight(&host_id, &thread_id);
                                } else if has_twin {
                                    let _ =
                                        coord.consume_remote_duplicate_twin(&host_id, &thread_id);
                                }
                                coord.last_page_event_isolated = true;
                                (None, None)
                            } else {
                                if !adjacent_unblocked.is_empty() {
                                    coord.remove_isolated_remote_history_seqs(
                                        &host_id,
                                        &thread_id,
                                        &adjacent_unblocked,
                                    );
                                }
                                let popped = if from_disambig_pending {
                                    coord.take_remote_disambiguating_pending(
                                        &host_id,
                                        &thread_id,
                                        Some(dir),
                                    )
                                } else {
                                    coord.take_remote_in_flight(&host_id, &thread_id, dir)
                                };
                                let prune = if from_disambig_pending {
                                    popped.as_ref().map(|(req, _)| {
                                        (
                                            host_id.clone(),
                                            thread_id.clone(),
                                            req.direction,
                                            req.cursor_seq,
                                        )
                                    })
                                } else {
                                    None
                                };
                                if let Some((ref req, _)) = popped {
                                    coord.clear_remote_disambiguation_for_req(req);
                                }
                                (popped, prune)
                            }
                        }
                    } else {
                        coord.record_isolated_remote_history_seqs(
                            &host_id,
                            &thread_id,
                            &candidate_new,
                        );
                        if coord.abandoned_remote_count(&host_id, &thread_id) > 0 {
                            let _ = coord.consume_abandoned_remote_in_flight(&host_id, &thread_id);
                        } else if coord.remote_duplicate_twin_count(&host_id, &thread_id) > 0 {
                            let _ = coord.consume_remote_duplicate_twin(&host_id, &thread_id);
                        }
                        coord.last_page_event_isolated = true;
                        (None, None)
                    };
                    let next_cmd = if decision.is_some()
                        && !coord.is_read_isolated()
                        && let Some((next_req, next_sw)) =
                            coord.take_next_remote_queued_for(&host_id, &thread_id)
                    {
                        coord
                            .remote_pending_dispatch_pages
                            .push_back((next_req.clone(), next_sw.clone()));
                        Some(build_remote_page_command(&next_req, next_sw))
                    } else {
                        None
                    };
                    (decision, prune_bp, next_cmd, effective_isolated)
                };

                if let Some((ph, pt, pdir, pcursor)) = prune_confirm_bp {
                    prune_remote_page_effects(ui, effects);
                    ui.pending_backpressure.borrow_mut().retain(|entry| {
                        !matches!(
                            &entry.command,
                            UiCommand::LoadRemoteTranscriptPage {
                                host_id: h,
                                thread_id: t,
                                before_seq,
                                after_seq,
                                ..
                            } if h == &ph
                                && t == &pt
                                && match pdir {
                                    PageDirection::Older => *before_seq == Some(pcursor),
                                    PageDirection::Newer => *after_seq == Some(pcursor),
                                }
                        )
                    });
                }

                if let Some((req, sw_id)) = matched_remote {
                    let filtered_items: Vec<SequencedTranscriptItem> =
                        if effective_isolated.is_empty() {
                            items
                        } else {
                            items
                                .into_iter()
                                .filter(|it| !effective_isolated.contains(&it.item_seq))
                                .collect()
                        };
                    let filtered_count = filtered_items.len();
                    let filtered_earliest_seq = filtered_items.iter().map(|i| i.item_seq).min();
                    let filtered_latest_seq = filtered_items.iter().map(|i| i.item_seq).max();
                    let remaining_isolated_in_dir = match dir {
                        PageDirection::Older => {
                            let new_earliest = filtered_earliest_seq
                                .into_iter()
                                .chain(ui_existing_seqs.first().copied())
                                .min();
                            new_earliest
                                .is_some_and(|e| effective_isolated.range(..e).next().is_some())
                        }
                        PageDirection::Newer => {
                            let new_latest = filtered_latest_seq
                                .into_iter()
                                .chain(ui_existing_seqs.last().copied())
                                .max();
                            new_latest.is_some_and(|l| {
                                l.checked_add(1).is_some_and(|next_seq| {
                                    effective_isolated.range(next_seq..).next().is_some()
                                })
                            })
                        }
                    };
                    let effective_has_more = has_more || remaining_isolated_in_dir;
                    let effective_reason = match dir {
                        PageDirection::Older => RemoteResyncReason::OlderHistoryPage {
                            has_more: effective_has_more,
                        },
                        PageDirection::Newer => RemoteResyncReason::NewerHistoryPage {
                            has_more: effective_has_more,
                        },
                    };
                    if let Some(CoreEvent::RemoteThreadResynced {
                        items: obs_items,
                        reason: obs_reason,
                        ..
                    }) = observer_clone.as_mut()
                    {
                        *obs_items = filtered_items.clone();
                        *obs_reason = effective_reason.clone();
                    }
                    let applied = ui
                        .model
                        .borrow_mut()
                        .apply_remote_thread_resynced_with_meta(
                            &host_id,
                            &thread_id,
                            filtered_items,
                            thread,
                            Some(pending_interactions),
                            effective_reason,
                        );
                    let after_len = ui
                        .model
                        .borrow()
                        .active_remote_thread
                        .as_ref()
                        .filter(|v| v.host_id == host_id && v.summary.thread_id == thread_id)
                        .map(|v| v.thread.transcript.len())
                        .unwrap_or(0);
                    if applied {
                        let _ = ui.clear_thread_needs_page_reload(&origin, &thread_id);
                        dirty.mark_thread_list_rebuild(origin.clone(), thread_id.clone());
                        dirty.mark_refresh_mounted_thread(origin, thread_id.clone());
                        dirty.sidebar = true;
                        dirty.workspace = true;
                        dirty.prompt_rail = true;
                        dirty.active_thread_changed = true;
                        effects.push(EffectRequest::EmitPageOutcome(PageOutcomeNotice {
                            consumer: req.consumer,
                            host_id: req.host_id,
                            shared_workspace_id: sw_id,
                            thread_id: req.thread_id,
                            direction: req.direction,
                            cursor_seq: req.cursor_seq,
                            generation: req.generation,
                            outcome: PageOutcomeKind::Landed {
                                items_count: filtered_count,
                                applied_count: after_len.saturating_sub(before_len),
                                has_more: effective_has_more,
                                earliest_seq: filtered_earliest_seq,
                                latest_seq: filtered_latest_seq,
                            },
                        }));
                    } else {
                        effects.push(EffectRequest::EmitPageOutcome(failed_page_outcome(
                            &req,
                            sw_id,
                            "远端会话当前未处于活动视图，历史页未落地",
                        )));
                    }
                } else {
                    // G02 + I01: isolated opposite-direction, non-adjacent cross-view, or
                    // unadvancing late/duplicate remote page reply MUST NEVER mutate `ui.model`
                    // or reach raw event observers after same-batch reduction.
                    suppress_isolated_page_observer = true;
                }
                if let Some(cmd) = next_remote_cmd {
                    effects.push(EffectRequest::DispatchCommand(Box::new(cmd)));
                }
            } else {
                // K01 + M01: Core's non-paginated `RemoteResyncReason::Reconnected` / `Lagged`
                // merges snapshots into its existing `view.items_by_seq` and emits the cumulative
                // item set (which may STILL contain previously isolated non-adjacent old pages like
                // `1..=40`). NEVER clear `isolated_remote_history_seqs` unless the gap is
                // contiguously bridged; filter BOTH `ui.model` and `observer_clone` consistently,
                // and record any newly landed sequences against active remote pagination slots!
                let (prev_has_older, prev_has_newer, prev_total, before_non_page_seqs) = {
                    let model = ui.model.borrow();
                    model
                        .active_remote_thread
                        .as_ref()
                        .filter(|v| v.host_id == host_id && v.summary.thread_id == thread_id)
                        .map(|v| {
                            (
                                v.thread.has_older_history,
                                v.thread.has_newer_history,
                                v.thread.total_transcript_items,
                                v.items_by_seq.keys().copied().collect::<BTreeSet<i64>>(),
                            )
                        })
                        .unwrap_or_else(|| (false, false, 0, BTreeSet::new()))
                };
                let raw_items_len = items.len();
                let event_total = thread
                    .as_ref()
                    .map(|s| s.total_transcript_items)
                    .unwrap_or(0);
                let reported_total = prev_total.max(event_total).max(raw_items_len);
                let existing_isolated = ui
                    .page_coordinator
                    .borrow()
                    .isolated_remote_history_seqs_for(&host_id, &thread_id);
                let (filtered_items, effective_isolated) = if existing_isolated.is_empty() {
                    (items, BTreeSet::new())
                } else {
                    let non_isolated_seqs: BTreeSet<i64> = items
                        .iter()
                        .map(|it| it.item_seq)
                        .filter(|s| !existing_isolated.contains(s))
                        .collect();
                    let mut unblocked = BTreeSet::new();
                    if let Some(&min_non_iso) = non_isolated_seqs.first() {
                        let mut probe = min_non_iso.checked_sub(1);
                        while let Some(seq) = probe {
                            if existing_isolated.contains(&seq) {
                                unblocked.insert(seq);
                                probe = seq.checked_sub(1);
                            } else {
                                break;
                            }
                        }
                    }
                    if let Some(&max_non_iso) = non_isolated_seqs.last() {
                        let mut probe = max_non_iso.checked_add(1);
                        while let Some(seq) = probe {
                            if existing_isolated.contains(&seq) {
                                unblocked.insert(seq);
                                probe = seq.checked_add(1);
                            } else {
                                break;
                            }
                        }
                    }
                    if !unblocked.is_empty() {
                        ui.page_coordinator
                            .borrow_mut()
                            .remove_isolated_remote_history_seqs(&host_id, &thread_id, &unblocked);
                    }
                    let effective_isolated: BTreeSet<i64> =
                        existing_isolated.difference(&unblocked).copied().collect();
                    let filtered: Vec<SequencedTranscriptItem> = if effective_isolated.is_empty() {
                        items
                    } else {
                        items
                            .into_iter()
                            .filter(|it| !effective_isolated.contains(&it.item_seq))
                            .collect()
                    };
                    if !effective_isolated.is_empty()
                        && let Some(CoreEvent::RemoteThreadResynced {
                            items: obs_items, ..
                        }) = observer_clone.as_mut()
                    {
                        *obs_items = filtered.clone();
                    }
                    (filtered, effective_isolated)
                };
                let applied = ui
                    .model
                    .borrow_mut()
                    .apply_remote_thread_resynced_with_meta(
                        &host_id,
                        &thread_id,
                        filtered_items,
                        thread,
                        Some(pending_interactions),
                        reason,
                    );
                if applied && !effective_isolated.is_empty() {
                    let mut model = ui.model.borrow_mut();
                    if let Some(v) = model
                        .active_remote_thread
                        .as_mut()
                        .filter(|v| v.host_id == host_id && v.summary.thread_id == thread_id)
                    {
                        let has_older_isolated = v
                            .thread
                            .earliest_loaded_seq
                            .is_some_and(|e| effective_isolated.range(..e).next().is_some());
                        let has_newer_isolated = v.thread.latest_loaded_seq.is_some_and(|l| {
                            l.checked_add(1).is_some_and(|next_seq| {
                                effective_isolated.range(next_seq..).next().is_some()
                            })
                        });
                        if has_older_isolated
                            || (v.items_by_seq.len() < reported_total && prev_has_older)
                        {
                            v.thread.has_older_history = true;
                        }
                        if has_newer_isolated
                            || (v.items_by_seq.len() < reported_total && prev_has_newer)
                        {
                            v.thread.has_newer_history = true;
                        }
                    }
                }
                let (active_sw, newly_landed_non_page_seqs) = {
                    let model = ui.model.borrow();
                    model
                        .active_remote_thread
                        .as_ref()
                        .filter(|v| v.host_id == host_id && v.summary.thread_id == thread_id)
                        .map(|v| {
                            let sw = (!v.shared_workspace_id.is_empty())
                                .then(|| v.shared_workspace_id.clone());
                            let newly: BTreeSet<i64> = if applied {
                                v.items_by_seq
                                    .keys()
                                    .copied()
                                    .filter(|s| !before_non_page_seqs.contains(s))
                                    .collect()
                            } else {
                                BTreeSet::new()
                            };
                            (sw, newly)
                        })
                        .unwrap_or_else(|| (None, BTreeSet::new()))
                };
                if applied && !newly_landed_non_page_seqs.is_empty() {
                    ui.page_coordinator
                        .borrow_mut()
                        .record_remote_slot_prefilled_seqs(
                            &host_id,
                            &thread_id,
                            &newly_landed_non_page_seqs,
                        );
                }
                if applied {
                    let _ = ui.clear_thread_needs_page_reload(&origin, &thread_id);
                    dirty.mark_thread_list_rebuild(origin.clone(), thread_id.clone());
                    dirty.mark_refresh_mounted_thread(origin, thread_id.clone());
                    dirty.sidebar = true;
                    dirty.workspace = true;
                    dirty.prompt_rail = true;
                    dirty.active_thread_changed = true;
                    // C06: for applied full resyncs, clear disappeared interactions only without
                    // unlocking uncertain entries lacking a confirmation ticket.
                    if ui.reconcile_remote_thread_interactions(
                        &host_id,
                        active_sw.as_deref(),
                        &thread_id,
                        None,
                    ) > 0
                    {
                        dirty.workspace = true;
                        dirty.transient = true;
                        if !ui.has_accepted_remote_interaction_in_flight(&host_id, &thread_id) {
                            effects.push(EffectRequest::PumpSerializedRemoteInteraction {
                                host_id: host_id.clone(),
                                thread_id: thread_id.clone(),
                            });
                        }
                    }
                }
            }
        }
        CoreEvent::RemoteThreadClosed { host_id, thread_id } => {
            let _ = ui.consume_opened_remote_stream(&host_id, &thread_id);
            let _ = ui.consume_uncertain_opened_stream(&host_id, &thread_id);
            // C01 + G01 + I01: always drain any tracked remote pagination waits and prune pending
            // remote page / disambiguation confirm effects for the closed view.
            for (req, sw_id) in
                drain_remote_pages_for_target_and_prune_backpressure(ui, &host_id, &thread_id, true)
            {
                effects.push(EffectRequest::EmitPageOutcome(failed_page_outcome(
                    &req,
                    sw_id,
                    "远端会话视图已关闭，历史分页已取消",
                )));
            }
            prune_remote_page_effects(ui, effects);
            // J12: if Core emits `Closed` right before `Opened` for the currently active remote
            // thread while `latest_selection` is `None` (cold-start without explicit selection)
            // and an accepted reopen is already in flight, preserve active-view ownership until
            // `RemoteThreadOpened` (or `Error("OpenRemoteThread")`) completes.
            let was_active_remote = ui
                .model
                .borrow()
                .active_remote_thread
                .as_ref()
                .is_some_and(|v| v.host_id == host_id && v.summary.thread_id == thread_id);
            let reopening_same_without_selection = was_active_remote
                && ui.latest_selection.borrow().is_none()
                && ui.accepted_remote_opens_count(&host_id, &thread_id) > 0;
            // L11: unconditionally clear any prior cold-start reopen marker on every
            // `RemoteThreadClosed`, re-arming only when closing the active remote view with a
            // matching accepted reopen already in flight and no explicit selection.
            ui.clear_reopening_remote_without_selection();
            if ui
                .model
                .borrow_mut()
                .apply_remote_thread_closed(&host_id, &thread_id)
            {
                if reopening_same_without_selection {
                    ui.transient
                        .borrow_mut()
                        .reopening_active_remote_without_selection =
                        Some((host_id.clone(), thread_id.clone()));
                }
                effects.push(EffectRequest::ClearRemoteStreamScope);
                dirty.mark_dispose_thread(Origin::Remote { host: host_id }, thread_id);
                dirty.sidebar = true;
                dirty.composer = true;
                dirty.workspace = true;
                dirty.prompt_rail = true;
                dirty.active_thread_changed = true;
            }
        }
        CoreEvent::RemotePromptSubmitted {
            draft_key,
            draft_version,
            ..
        } => {
            // F2: queued remote submissions must NEVER wipe newer edits in the live composer draft.
            if !draft_key.starts_with(QUEUED_SUBMIT_ORIGIN_PREFIX) {
                let cleared = ui
                    .model
                    .borrow_mut()
                    .clear_draft_if_version_matches(Some(&draft_key), draft_version);
                if cleared {
                    ui.record_draft_saved(&draft_key, draft_version, true);
                }
            }
            dirty.composer = true;
            dirty.sidebar = true;
        }
        CoreEvent::RemoteThreadStopped { host_id, thread_id } => {
            let prev_state = ui
                .model
                .borrow()
                .active_remote_thread
                .as_ref()
                .filter(|v| v.host_id == host_id && v.summary.thread_id == thread_id)
                .map(|v| v.summary.state.clone())
                .unwrap_or(workbench_core::model::ThreadRunState::Idle);
            let transition = ThreadTransitionRecord {
                host_id: Some(host_id),
                thread_id,
                prev_running: prev_state.is_running(),
                prev_state,
                next_state: workbench_core::model::ThreadRunState::Idle,
                was_user_stop: true,
            };
            ui.record_thread_transition(transition.clone());
            emitted_transition = Some(transition);
            dirty.composer = true;
            dirty.sidebar = true;
            dirty.transient = true;
        }
        CoreEvent::RemoteCapabilitiesLoaded(caps) => {
            ui.model.borrow_mut().apply_remote_capabilities_loaded(caps);
            dirty.composer = true;
            dirty.peers = true;
        }
        CoreEvent::RemoteThreadConfigUpdated {
            host_id,
            thread_id,
            model_id,
            thinking_level,
        } => {
            if ui.model.borrow_mut().apply_remote_thread_config_updated(
                &host_id,
                &thread_id,
                model_id,
                thinking_level,
            ) {
                dirty.composer = true;
            }
        }
        CoreEvent::RemoteWorkspaceDirLoaded {
            host_id,
            shared_workspace_id,
            relative_path,
            entries,
        } => {
            ui.transient.borrow_mut().remote_workspace_dir = Some(RemoteWorkspaceDirSnapshot {
                host_id,
                shared_workspace_id,
                relative_path,
                entries,
            });
            dirty.workspace = true;
            dirty.transient = true;
        }
        CoreEvent::RemoteWorkspaceFileLoaded {
            host_id,
            shared_workspace_id,
            relative_path,
            content,
            total_bytes,
            truncated,
            is_binary,
        } => {
            ui.transient.borrow_mut().remote_workspace_file = Some(RemoteWorkspaceFileSnapshot {
                host_id,
                shared_workspace_id,
                relative_path,
                content,
                total_bytes,
                truncated,
                is_binary,
            });
            dirty.workspace = true;
            dirty.transient = true;
        }
        CoreEvent::RemoteThreadChangesLoaded {
            host_id,
            thread_id,
            changes,
        } => {
            if ui
                .model
                .borrow_mut()
                .apply_remote_thread_changes_loaded(&host_id, &thread_id, changes)
            {
                dirty.workspace = true;
            }
        }
        CoreEvent::RemoteHostPendingInteractionsSynced {
            host_id,
            is_append,
            pending_interactions,
        } => {
            ui.model
                .borrow_mut()
                .apply_remote_host_pending_interactions_synced(
                    &host_id,
                    is_append,
                    pending_interactions,
                );
            dirty.sidebar = true;
            dirty.workspace = true;
        }
        CoreEvent::RemoteInteractionResolved {
            host_id,
            thread_id,
            interaction_id,
            resolution,
            state,
            pending_interactions,
            ..
        } => {
            // F09: capture the unique `shared_workspace_id` BEFORE `apply_remote_interaction_resolved`
            // removes `pending_interactions` from `WorkbenchStore` so observers & lock clearing
            // retain exact workspace isolation even when the event omits `shared_workspace_id`.
            let resolved_sw: Option<String> = {
                let from_accepted = {
                    let tr = ui.transient.borrow();
                    let ws_set: BTreeSet<String> = tr
                        .accepted_interaction_attempts
                        .keys()
                        .filter(|k| {
                            k.host_id.as_deref() == Some(host_id.as_str())
                                && k.thread_id == thread_id
                                && k.interaction_id == interaction_id
                        })
                        .filter_map(|k| k.shared_workspace_id.clone())
                        .filter(|s| !s.is_empty())
                        .collect();
                    (ws_set.len() == 1)
                        .then(|| ws_set.into_iter().next())
                        .flatten()
                };
                from_accepted.or_else(|| {
                    let model = ui.model.borrow();
                    if let Some(active) = model.active_remote_thread.as_ref()
                        && active.host_id == host_id
                        && active.summary.thread_id == thread_id
                        && !active.shared_workspace_id.is_empty()
                    {
                        return Some(active.shared_workspace_id.clone());
                    }
                    model.remote_host_states.get(&host_id).and_then(|st| {
                        let ws_set: BTreeSet<String> = st
                            .pending_interactions
                            .iter()
                            .filter(|p| {
                                p.thread_id == thread_id
                                    && p.interaction_id == interaction_id
                                    && !p.shared_workspace_id.is_empty()
                            })
                            .map(|p| p.shared_workspace_id.clone())
                            .collect();
                        (ws_set.len() == 1)
                            .then(|| ws_set.into_iter().next())
                            .flatten()
                    })
                })
            };
            ui.record_resolved_remote_interaction_workspace(
                host_id.clone(),
                thread_id.clone(),
                interaction_id.clone(),
                resolved_sw.clone(),
            );

            // F5: look up real transcript `item.id()` from the returned index and bump `meta_rev`
            // directly so strictly row-scoped consumers update immediately without key rebuilds.
            let real_item_id: Option<String> = {
                let mut model = ui.model.borrow_mut();
                let row_idx = model.apply_remote_interaction_resolved(
                    &host_id,
                    &thread_id,
                    &interaction_id,
                    resolution,
                    state,
                    pending_interactions,
                );
                row_idx.and_then(|idx| {
                    model
                        .active_remote_thread
                        .as_ref()
                        .filter(|v| v.host_id == host_id && v.summary.thread_id == thread_id)
                        .and_then(|v| v.thread.transcript.get(idx))
                        .map(|item| item.id().to_owned())
                })
            };
            if let Some(item_id) = real_item_id {
                dirty.mark_row_meta(RowKey::remote(host_id.clone(), thread_id.clone(), item_id));
            }
            // K03 + M06: single-writer 1:1 network responsibility conservation — one
            // `RemoteInteractionResolved` event retires at most ONE network attempt (either the
            // active accepted attempt OR, strictly when none was active, the earliest matching
            // unobserved attempt).
            if ui.settle_remote_interaction_resolved(
                &host_id,
                resolved_sw.as_deref(),
                &thread_id,
                &interaction_id,
            ) {
                dirty.transient = true;
            }
            if !ui.has_accepted_remote_interaction_in_flight(&host_id, &thread_id) {
                effects.push(EffectRequest::PumpSerializedRemoteInteraction { host_id, thread_id });
            }
            dirty.sidebar = true;
            dirty.workspace = true;
        }
        CoreEvent::RemoteDelegationsReconciled { host_id, updated } => {
            ui.transient.borrow_mut().last_remote_delegations_reconciled =
                Some(RemoteDelegationsReconciledSnapshot { host_id, updated });
            dirty.sidebar = true;
            dirty.peers = true;
            dirty.transient = true;
        }
        CoreEvent::ThreadForked {
            thread,
            fork_info,
            excerpt_draft_text,
            worktree,
        } => {
            let tid = thread.id.clone();
            ui.model.borrow_mut().apply_thread_forked(
                thread,
                fork_info,
                excerpt_draft_text,
                worktree,
            );
            effects.push(EffectRequest::DispatchCommand(Box::new(
                UiCommand::SelectThread {
                    thread_id: tid,
                    tail_limit: DEFAULT_TRANSCRIPT_PAGE_SIZE,
                },
            )));
            dirty.sidebar = true;
            dirty.session_tabs = true;
        }
        CoreEvent::ThreadDescendantCount {
            thread_id,
            active_descendant_count,
        } => {
            ui.transient
                .borrow_mut()
                .thread_descendant_counts
                .insert(thread_id, active_descendant_count);
            dirty.overlay = true;
            dirty.transient = true;
        }
        CoreEvent::ThreadArchived {
            archived_thread_ids,
            archived_threads,
            ..
        } => {
            let archived_set: BTreeSet<&str> =
                archived_thread_ids.iter().map(String::as_str).collect();
            let (prev_workspace, affected_active) = {
                let model = ui.model.borrow();
                let ws = model
                    .active_thread()
                    .map(|t| t.workspace_id.clone())
                    .unwrap_or_else(|| model.active_workspace_id.clone());
                let active_model_archived = model.active_remote_thread.is_none()
                    && model
                        .active_thread_id
                        .as_deref()
                        .is_some_and(|id| archived_set.contains(id));
                let active_tab_archived = ui
                    .session_tabs
                    .borrow()
                    .active_tab
                    .as_deref()
                    .and_then(|k| k.strip_prefix("local:"))
                    .is_some_and(|id| archived_set.contains(id));
                let sel_archived = ui.latest_selection.borrow().as_ref().is_some_and(|sel| {
                    matches!(
                        sel,
                        LatestSelectionTarget::Thread {
                            host_id: None,
                            thread_id,
                            ..
                        } if archived_set.contains(thread_id.as_str())
                    )
                });
                (
                    ws,
                    active_model_archived || active_tab_archived || sel_archived,
                )
            };
            let tab_keys: Vec<String> = archived_thread_ids
                .iter()
                .map(|tid| local_thread_pref_key(tid))
                .collect();
            for tid in &archived_thread_ids {
                dirty.mark_dispose_thread(Origin::Local, tid.clone());
            }
            {
                let mut model = ui.model.borrow_mut();
                // R2-06: when `affected_active` is true, clear `active_thread_id` before calling
                // Core's `apply_threads_archived` so its legacy `updated_at_ms` fallback never
                // selects a different thread and prematurely evicts the real session-tab
                // successor's resident transcript before `converge_active_target_after_removal`!
                if affected_active
                    && model
                        .active_thread_id
                        .as_deref()
                        .is_some_and(|id| archived_set.contains(id))
                {
                    model.active_thread_id = None;
                }
                model.apply_threads_archived(&archived_thread_ids, archived_threads);
            }
            // R2-06: synchronously remove archived thread tabs and converge active tab, model,
            // `latest_selection`, recovery target, and preferences onto ONE single successor!
            let _ = ui.remove_session_tabs_authoritative(&tab_keys);
            if affected_active {
                converge_active_target_after_removal(
                    ui,
                    &prev_workspace,
                    &archived_set,
                    &[],
                    dirty,
                    effects,
                );
            }
            let _ = super::dispatch::prune_invalid_navigation_backpressure(ui);
            dirty.sidebar = true;
            dirty.session_tabs = true;
            dirty.settings = true;
            dirty.active_thread_changed = true;
        }
        CoreEvent::ThreadUnarchived {
            restored_threads,
            archived_threads,
            ..
        } => {
            ui.model
                .borrow_mut()
                .apply_threads_unarchived(restored_threads, archived_threads);
            dirty.sidebar = true;
            dirty.settings = true;
        }
        CoreEvent::ArchivedThreadsLoaded(archived_threads)
        | CoreEvent::ArchivedThreadsPurged {
            archived_threads, ..
        } => {
            ui.model
                .borrow_mut()
                .apply_archived_threads_loaded(archived_threads);
            dirty.settings = true;
        }
        CoreEvent::LocalSessionsScanned(summary) => {
            ui.transient.borrow_mut().last_local_sessions_scan = Some(summary);
            dirty.overlay = true;
            dirty.transient = true;
        }
        CoreEvent::LocalSessionsImported(outcome) => {
            // E07 + G05 + G06 + G07: classify against Core-accepted batches, enqueue per-event
            // FIFO attribution, and NEVER clear the receipt of a batch still queued unaccepted!
            let attribution = ui.classify_and_consume_imported_outcome(&outcome);
            let receipt_seq = ui
                .transient
                .borrow()
                .last_import_dispatch_receipt
                .as_ref()
                .map(|r| r.seq);
            let receipt_is_queued_unaccepted =
                receipt_seq.is_some_and(|seq| ui.is_import_batch_queued_unaccepted(seq));
            {
                let mut tr = ui.transient.borrow_mut();
                tr.push_import_outcome_attribution(attribution.clone());
                tr.last_local_sessions_import = Some(LocalSessionsImportSummary {
                    imported_count: outcome.imported_count,
                    skipped_duplicate_count: outcome.skipped_duplicate_count,
                    failed_count: outcome.failed_count,
                    errors: outcome.errors,
                });
                match attribution {
                    ImportOutcomeAttribution::LateUncertainBatch { .. } => {
                        // Keep active or queued-unaccepted batch B's receipt and lock intact!
                    }
                    ImportOutcomeAttribution::Unattributed if receipt_is_queued_unaccepted => {
                        // G06: never clear a queued-unaccepted batch B's dispatch receipt!
                    }
                    ImportOutcomeAttribution::AmbiguousWithActiveBatch { .. } => {
                        tr.import_terminal_failure = None;
                        if !receipt_is_queued_unaccepted {
                            tr.last_import_dispatch_receipt = None;
                        }
                        tr.accepted_in_flight_import_seq = None;
                        tr.import_lagged_while_in_flight = false;
                        tr.import_uncertain_outcome = None;
                    }
                    ImportOutcomeAttribution::ActiveBatch { .. }
                    | ImportOutcomeAttribution::Unattributed => {
                        tr.import_terminal_failure = None;
                        if !receipt_is_queued_unaccepted {
                            tr.last_import_dispatch_receipt = None;
                        }
                        tr.accepted_in_flight_import_seq = None;
                        tr.import_lagged_while_in_flight = false;
                        tr.import_uncertain_outcome = None;
                    }
                }
            }
            ui.model
                .borrow_mut()
                .apply_local_sessions_imported(outcome.workspaces, outcome.imported_threads);
            dirty.sidebar = true;
            dirty.settings = true;
            dirty.overlay = true;
            dirty.transient = true;
        }
        CoreEvent::CodexConfigWarning { message } => {
            effects.push(EffectRequest::ShowToast {
                tone: ToastTone::Warning,
                message,
                dedup_key: Some("codex-config-warning".to_owned()),
            });
        }
        CoreEvent::CodexRateLimitsUpdated(snapshot) => {
            *ui.codex_rate_limits.borrow_mut() = snapshot;
            dirty.usage = true;
            dirty.composer = true;
        }
        CoreEvent::BtwExplainDelta {
            request_id,
            thread_id,
            delta,
        } => {
            let mut map = ui.btw_streams.borrow_mut();
            let entry = map
                .entry(request_id.clone())
                .or_insert_with(|| BtwStreamState {
                    request_id,
                    thread_id,
                    content: String::new(),
                    finished: false,
                    ok: true,
                    error: None,
                });
            entry.content.push_str(&delta);
            dirty.btw_stream = true;
        }
        CoreEvent::BtwExplainFinished {
            request_id,
            thread_id,
            ok,
            error,
        } => {
            let mut map = ui.btw_streams.borrow_mut();
            let entry = map
                .entry(request_id.clone())
                .or_insert_with(|| BtwStreamState {
                    request_id,
                    thread_id,
                    content: String::new(),
                    finished: true,
                    ok,
                    error: error.clone(),
                });
            entry.finished = true;
            entry.ok = ok;
            entry.error = error;
            dirty.btw_stream = true;
            dirty.aux = true;
        }
        CoreEvent::McpBridgeStatusUpdated(status) => {
            ui.model.borrow_mut().apply_mcp_bridge_status(status);
            dirty.peers = true;
            dirty.settings = true;
        }
        CoreEvent::NextPromptsReady {
            thread_id,
            user_item_id,
            user_item_seq,
            candidates,
        } => {
            ui.transient.borrow_mut().next_prompts = Some(NextPromptsSnapshot {
                thread_id,
                user_item_id,
                user_item_seq,
                candidates,
            });
            dirty.composer = true;
            dirty.transient = true;
        }
        CoreEvent::PredictionTailPending { thread_id, pending } => {
            ui.transient
                .borrow_mut()
                .prediction_tail_pending
                .insert(thread_id, pending);
            dirty.composer = true;
            dirty.transient = true;
        }
        CoreEvent::WatchdogStatusUpdated { alerts } => {
            *ui.watchdog_alerts.borrow_mut() = alerts;
            dirty.sidebar = true;
            dirty.workspace = true;
        }
        CoreEvent::Error { operation, message } => {
            // R2-03 / P2-08: clear failed pending create ONLY when `operation` precisely matches
            // the pending creation's origin & target (never let an unrelated `SubmitPrompt` error
            // on another session clear a remote pending create!).
            let (base_op, target_arg) = super::recovery::parse_operation_and_target(&operation);
            // R2-04: while post-Lagged FIFO snapshot fence or unconfirmed live-channel lag is
            // active, drop stale pre-Lagged read errors completely without touching coordinator
            // slots or showing misleading toasts.
            if base_op == "SearchThreads" && ui.search_coordinator.borrow().is_read_isolated() {
                return;
            }
            if matches!(
                base_op,
                "LoadOlderTranscriptPage"
                    | "LoadTranscriptUntilSeq"
                    | "LoadNewerTranscriptPage"
                    | "LoadRemoteTranscriptPage"
            ) {
                let mut coord = ui.page_coordinator.borrow_mut();
                if coord.is_read_isolated() {
                    coord.last_page_event_isolated = true;
                    return;
                }
            }
            if base_op == "OpenRemoteThread"
                && let Some(arg) = target_arg
                && let Some((h, t)) = arg.split_once('/')
            {
                let _ = ui.consume_accepted_remote_open(h, t);
                ui.on_remote_open_error(h, t);
                ui.maybe_reset_remote_stream_mirror_uncertain();
            } else if base_op == "RemoteThreadStream"
                && let Some(arg) = target_arg
                && let Some((h, t)) = arg.split_once('/')
            {
                // R2-03 / R-205i: `Error("RemoteThreadStream")` carries no stream generation ID
                // and may originate from an unobserved auto-opened stream whose `Opened` frame was
                // dropped by `Lagged` even after all UI mirrors appear empty. Update stream mirrors
                // only and NEVER consume `accepted_remote_opens`.
                let _ = ui.consume_opened_remote_stream(h, t);
                let _ = ui.consume_uncertain_opened_stream(h, t);
                ui.maybe_reset_remote_stream_mirror_uncertain();
            }
            let mut cleared = false;
            {
                let mut slot = ui.pending_thread_create.borrow_mut();
                let matches_pending = slot.as_ref().is_some_and(|p| {
                    if !p.is_accepted() && !p.is_expired_awaiting_verification() {
                        return false;
                    }
                    match p.origin {
                        PendingCreateOrigin::Remote => {
                            if base_op != "CreateRemoteThread" {
                                return false;
                            }
                            match target_arg {
                                None => true,
                                Some(arg) => {
                                    let host_match = p.host_id.as_deref().is_some_and(|h| arg == h);
                                    let pair_match = p
                                        .host_id
                                        .as_deref()
                                        .zip(p.shared_workspace_id.as_deref())
                                        .is_some_and(|(h, sw)| arg == format!("{h}/{sw}"));
                                    host_match || pair_match
                                }
                            }
                        }
                        PendingCreateOrigin::Local => {
                            if !matches!(
                                base_op,
                                "CreateThread"
                                    | "SubmitPrompt"
                                    | "SubmitAnnotatedPrompt"
                                    | "SubmitMediaPrompt"
                            ) {
                                return false;
                            }
                            let on_local_create =
                                ui.latest_selection.borrow().as_ref().is_some_and(|sel| {
                                    matches!(
                                        sel,
                                        LatestSelectionTarget::NewThread {
                                            generation,
                                            host_id: None,
                                            ..
                                        } if *generation == p.selection_gen
                                    )
                                });
                            target_arg.is_none()
                                && (on_local_create || p.is_expired_awaiting_verification())
                        }
                    }
                });
                if matches_pending {
                    *slot = None;
                    cleared = true;
                }
            }
            // R2-03 (P1-1a / P2-2): if this `CreateRemoteThread` error did NOT match the active
            // `pending_thread_create` slot (whether the slot is empty or occupied by a different
            // `(H2, W2)` or local creation), pop one matching entry from
            // `unresolved_expired_remote_creates` (excluding the active slot's own `(H2, W2)`).
            if !cleared && base_op == "CreateRemoteThread" {
                let active_slot_remote_key: Option<(String, String)> = {
                    let slot = ui.pending_thread_create.borrow();
                    slot.as_ref().and_then(|p| {
                        if p.origin == PendingCreateOrigin::Remote {
                            p.host_id.as_ref().map(|h| {
                                (h.clone(), p.shared_workspace_id.clone().unwrap_or_default())
                            })
                        } else {
                            None
                        }
                    })
                };
                let mut unresolved = ui.unresolved_expired_remote_creates.borrow_mut();
                let is_excluded = |k: &(String, String)| active_slot_remote_key.as_ref() == Some(k);
                let matched_key = match target_arg {
                    Some(arg) => unresolved
                        .keys()
                        .find(|k| !is_excluded(*k) && arg == format!("{}/{}", k.0, k.1).as_str())
                        .or_else(|| {
                            unresolved
                                .keys()
                                .find(|k| !is_excluded(*k) && arg == k.0.as_str())
                        })
                        .cloned(),
                    None => {
                        let mut candidates = unresolved.keys().filter(|k| !is_excluded(*k));
                        let first = candidates.next().cloned();
                        if candidates.next().is_none() {
                            first
                        } else {
                            None
                        }
                    }
                };
                if let Some(key) = matched_key
                    && let Some(queue) = unresolved.get_mut(&key)
                {
                    let _ = queue.pop_front();
                    if queue.is_empty() {
                        unresolved.remove(&key);
                    }
                    cleared = true;
                }
            }
            if cleared {
                {
                    let mut tr = ui.transient.borrow_mut();
                    tr.last_submit_rejection = Some(format!("{operation}: {message}"));
                    tr.remote_create_verification_notice = None;
                }
                dirty.composer = true;
                dirty.transient = true;
            }
            // P1-2 / B05 / E07 / G05 / G06 / G07: classify batchless `ImportLocalSessions` error
            // against uncertain vs active batches, push FIFO attribution, and NEVER clear a
            // queued-unaccepted batch's receipt or lock!
            if base_op == "ImportLocalSessions" {
                let err_attr = ui.classify_and_consume_import_error();
                let receipt_seq = ui
                    .transient
                    .borrow()
                    .last_import_dispatch_receipt
                    .as_ref()
                    .map(|r| r.seq);
                let receipt_is_queued_unaccepted =
                    receipt_seq.is_some_and(|seq| ui.is_import_batch_queued_unaccepted(seq));
                let mut tr = ui.transient.borrow_mut();
                tr.push_import_error_attribution(err_attr.clone());
                let preserve_queued =
                    matches!(
                        err_attr,
                        ImportOutcomeAttribution::LateUncertainBatch { .. }
                    ) || (matches!(err_attr, ImportOutcomeAttribution::Unattributed)
                        && receipt_is_queued_unaccepted);
                if !preserve_queued {
                    tr.import_terminal_failure = None;
                    if !receipt_is_queued_unaccepted {
                        tr.last_import_dispatch_receipt = None;
                    }
                    tr.accepted_in_flight_import_seq = None;
                    tr.import_lagged_while_in_flight = false;
                    tr.import_uncertain_outcome = None;
                }
                dirty.overlay = true;
                dirty.transient = true;
            }
            // E04 + N11: reclaim solicited hydration permit strictly according to PumpDriver's
            // FIFO-front classification (NEVER touch `UiStore` solicited permits when the front
            // was a `Recovery` batch; retain legacy front fallback only for direct `reduce()` tests).
            if base_op == "HydratePinnedThreads" {
                let pump_err_owner = ui
                    .transient
                    .borrow_mut()
                    .current_frame_hydrate_error_classified_by_pump
                    .take();
                match pump_err_owner {
                    Some(Some(ticket)) => ui.remove_solicited_hydrate_permit_completely(ticket),
                    Some(None) => {}
                    None => ui.reclaim_front_solicited_hydrate_permit(),
                }
            }
            // P1-07 / B03 / C04 / C05 / E06: SOLE attribution entry point for approval AND question
            // Core errors. Considers ONLY Core-accepted in-flight attempts (never queued-unaccepted).
            // Ambiguous multi-candidate errors emit protected `SolicitInteractionReconcile` reads.
            if matches!(
                base_op,
                "ResolveApproval"
                    | "ResolveApprovalForSession"
                    | "ResolveQuestion"
                    | "ResolveMultiQuestion"
                    | "CancelQuestion"
                    | "ResolveRemoteInteraction"
            ) {
                let attr = ui
                    .fail_or_mark_ambiguous_interaction_submissions_on_core_error_detailed(
                        base_op, target_arg, &message,
                    );
                if attr.unlocked > 0 {
                    dirty.workspace = true;
                    dirty.transient = true;
                    if base_op == "ResolveRemoteInteraction"
                        && let Some((err_host, err_tid)) = target_arg
                            .and_then(|arg| arg.split_once('/'))
                            .filter(|(h, t)| !h.trim().is_empty() && !t.trim().is_empty())
                        && !ui.has_accepted_remote_interaction_in_flight(err_host, err_tid)
                    {
                        effects.push(EffectRequest::PumpSerializedRemoteInteraction {
                            host_id: err_host.to_owned(),
                            thread_id: err_tid.to_owned(),
                        });
                    }
                }
                if let Some(ticket) = attr.ambiguous_ticket {
                    dirty.transient = true;
                    effects.push(EffectRequest::SolicitInteractionReconcile {
                        ticket,
                        local_thread_ids: attr.local_thread_ids,
                        remote_targets: attr.remote_targets,
                    });
                } else if base_op == "ResolveRemoteInteraction"
                    && let Some((err_host, err_tid)) = target_arg
                        .and_then(|arg| arg.split_once('/'))
                        .filter(|(h, t)| !h.trim().is_empty() && !t.trim().is_empty())
                    && ui.has_uncertain_remote_interaction(err_host, err_tid)
                {
                    // I03 + I04: absorbing an ambiguous late error flips `Q` to `uncertain`, so
                    // refresh workspace/transient signals immediately for card manual-refresh UI.
                    dirty.workspace = true;
                    dirty.transient = true;
                }
            }
            // R2-04 / P1-14: release failed single-flight search/page slot, attribute search errors
            // strictly to the failed consumer, and pump next valid queued item!
            let mut suppress_page_error_toast = false;
            if base_op == "SearchThreads" {
                let (failed_consumer, next_search) = {
                    let mut coord = ui.search_coordinator.borrow_mut();
                    let failed_req = coord.in_flight.take().or_else(|| {
                        let take_pending = coord.pending_dispatch.as_ref().is_some_and(|req| {
                            !has_queued_read_backpressure(
                                ui,
                                &ReadTrackMeta::Search {
                                    consumer: req.consumer,
                                    generation: req.generation,
                                },
                            )
                        });
                        if take_pending {
                            coord.pending_dispatch.take()
                        } else {
                            None
                        }
                    });
                    coord.fence_notice_active = false;
                    coord.last_error = Some(format!("{operation}: {message}"));
                    let failed_consumer = if let Some(ref failed) = failed_req {
                        let mut tr = ui.transient.borrow_mut();
                        match failed.consumer {
                            SearchConsumer::Palette => {
                                if failed.generation == coord.palette_generation {
                                    tr.palette_search_error =
                                        Some((failed.generation, message.clone()));
                                }
                            }
                            SearchConsumer::Sidebar => {
                                if failed.generation == coord.sidebar_generation {
                                    tr.sidebar_search_error =
                                        Some((failed.generation, message.clone()));
                                }
                            }
                        }
                        Some(failed.consumer)
                    } else {
                        None
                    };
                    let next = if !coord.is_busy() {
                        coord.take_next_queued()
                    } else {
                        None
                    };
                    if let Some(ref n) = next {
                        coord.pending_dispatch = Some(n.clone());
                        *ui.active_search.borrow_mut() = Some(n.clone());
                    } else if !coord.is_busy() {
                        *ui.active_search.borrow_mut() = None;
                    }
                    (failed_consumer, next)
                };
                match failed_consumer {
                    Some(SearchConsumer::Palette) => {
                        dirty.overlay = true;
                        dirty.transient = true;
                    }
                    Some(SearchConsumer::Sidebar) => {
                        dirty.sidebar = true;
                        dirty.transient = true;
                    }
                    None => {}
                }
                if let Some(next) = next_search {
                    let read_track = ReadTrackMeta::Search {
                        consumer: next.consumer,
                        generation: next.generation,
                    };
                    effects.push(EffectRequest::DispatchTrackedRead {
                        command: Box::new(UiCommand::SearchThreads {
                            query: next.query,
                            inbox_only: next.inbox_only,
                            page: next.page,
                            page_size: next.page_size,
                        }),
                        read_track,
                    });
                }
            } else if matches!(
                base_op,
                "LoadOlderTranscriptPage" | "LoadTranscriptUntilSeq"
            ) {
                let (failed_req, next_page) = {
                    let mut coord = ui.page_coordinator.borrow_mut();
                    let failed_req = coord.older_in_flight.take().or_else(|| {
                        let take_pending = coord.older_pending_dispatch.as_ref().is_some_and(|r| {
                            !has_queued_read_backpressure(
                                ui,
                                &ReadTrackMeta::Page {
                                    consumer: r.consumer,
                                    direction: PageDirection::Older,
                                    generation: r.generation,
                                },
                            )
                        });
                        if take_pending {
                            coord.older_pending_dispatch.take()
                        } else {
                            None
                        }
                    });
                    if let Some(ref f) = failed_req {
                        coord.remove_request_tracking(
                            f.consumer,
                            PageDirection::Older,
                            f.generation,
                        );
                    }
                    coord.fence_notice_active = false;
                    coord.last_error = Some(format!("{operation}: {message}"));
                    let next = if coord.older_in_flight.is_none()
                        && coord.older_pending_dispatch.is_none()
                    {
                        coord.take_next_queued(PageDirection::Older)
                    } else {
                        None
                    };
                    if let Some(ref n) = next {
                        coord.older_pending_dispatch = Some(n.clone());
                        *ui.active_page_request.borrow_mut() = Some(n.clone());
                    } else {
                        *ui.active_page_request.borrow_mut() = coord
                            .older_in_flight
                            .clone()
                            .or_else(|| coord.older_pending_dispatch.clone())
                            .or_else(|| coord.newer_in_flight.clone())
                            .or_else(|| coord.newer_pending_dispatch.clone());
                    }
                    (failed_req, next)
                };
                if let Some(failed) = failed_req {
                    effects.push(EffectRequest::EmitPageOutcome(failed_page_outcome(
                        &failed,
                        None,
                        message.clone(),
                    )));
                } else {
                    ui.page_coordinator.borrow_mut().last_page_event_isolated = true;
                    suppress_isolated_page_observer = true;
                    suppress_page_error_toast = true;
                }
                if let Some(next) = next_page {
                    let read_track = ReadTrackMeta::Page {
                        consumer: next.consumer,
                        direction: next.direction,
                        generation: next.generation,
                    };
                    effects.push(EffectRequest::DispatchTrackedRead {
                        command: Box::new(build_page_command(&next)),
                        read_track,
                    });
                }
            } else if base_op == "LoadNewerTranscriptPage" {
                let (failed_req, next_page) = {
                    let mut coord = ui.page_coordinator.borrow_mut();
                    let failed_req = coord.newer_in_flight.take().or_else(|| {
                        let take_pending = coord.newer_pending_dispatch.as_ref().is_some_and(|r| {
                            !has_queued_read_backpressure(
                                ui,
                                &ReadTrackMeta::Page {
                                    consumer: r.consumer,
                                    direction: PageDirection::Newer,
                                    generation: r.generation,
                                },
                            )
                        });
                        if take_pending {
                            coord.newer_pending_dispatch.take()
                        } else {
                            None
                        }
                    });
                    if let Some(ref f) = failed_req {
                        coord.remove_request_tracking(
                            f.consumer,
                            PageDirection::Newer,
                            f.generation,
                        );
                    }
                    coord.fence_notice_active = false;
                    coord.last_error = Some(format!("{operation}: {message}"));
                    let next = if coord.newer_in_flight.is_none()
                        && coord.newer_pending_dispatch.is_none()
                    {
                        coord.take_next_queued(PageDirection::Newer)
                    } else {
                        None
                    };
                    if let Some(ref n) = next {
                        coord.newer_pending_dispatch = Some(n.clone());
                        *ui.active_page_request.borrow_mut() = Some(n.clone());
                    } else {
                        *ui.active_page_request.borrow_mut() = coord
                            .newer_in_flight
                            .clone()
                            .or_else(|| coord.newer_pending_dispatch.clone())
                            .or_else(|| coord.older_in_flight.clone())
                            .or_else(|| coord.older_pending_dispatch.clone());
                    }
                    (failed_req, next)
                };
                if let Some(failed) = failed_req {
                    effects.push(EffectRequest::EmitPageOutcome(failed_page_outcome(
                        &failed,
                        None,
                        message.clone(),
                    )));
                } else {
                    ui.page_coordinator.borrow_mut().last_page_event_isolated = true;
                    suppress_isolated_page_observer = true;
                    suppress_page_error_toast = true;
                }
                if let Some(next) = next_page {
                    let read_track = ReadTrackMeta::Page {
                        consumer: next.consumer,
                        direction: next.direction,
                        generation: next.generation,
                    };
                    effects.push(EffectRequest::DispatchTrackedRead {
                        command: Box::new(build_page_command(&next)),
                        read_track,
                    });
                }
            } else if base_op == "LoadRemoteTranscriptPage" {
                // C01 + E02: NEVER fall back to ordinary `remote_pending_dispatch_pages`.
                // When disambiguating an ambiguous late error, move `(p_req, p_sw)` into
                // `remote_pending_dispatch_pages` + `remote_disambiguating_pending_gens` so the
                // confirmation read shares full backpressure-promotion / exhaustion / cancellation
                // lifecycle and guarantees a single terminal `PageOutcomeNotice`!
                if let Some((err_host, err_tid)) = target_arg
                    .and_then(|arg| arg.split_once('/'))
                    .filter(|(h, t)| !h.trim().is_empty() && !t.trim().is_empty())
                {
                    let (failed_remote, disambig_cmd, prune_confirm_bp, next_remote_cmd, isolated) = {
                        let mut coord = ui.page_coordinator.borrow_mut();
                        let has_abandoned = coord.abandoned_remote_count(err_host, err_tid) > 0;
                        let has_twin = coord.remote_duplicate_twin_count(err_host, err_tid) > 0;
                        if let Some((p_req, _p_sw)) =
                            coord.peek_remote_in_flight(err_host, err_tid).cloned()
                        {
                            let disambig_key = (
                                err_host.to_owned(),
                                err_tid.to_owned(),
                                p_req.direction,
                                p_req.generation,
                            );
                            if (has_abandoned || has_twin)
                                && coord
                                    .remote_disambiguation_keys
                                    .insert(disambig_key.clone())
                            {
                                coord.remote_disambiguation_retried.insert(p_req.generation);
                                if has_abandoned {
                                    let _ =
                                        coord.consume_abandoned_remote_in_flight(err_host, err_tid);
                                } else {
                                    let _ = coord.consume_remote_duplicate_twin(err_host, err_tid);
                                }
                                let moved =
                                    coord.take_remote_in_flight(err_host, err_tid, p_req.direction);
                                if let Some((m_req, m_sw)) = moved {
                                    let confirm_dir = m_req.direction;
                                    let confirm_gen = m_req.generation;
                                    let confirm_cmd =
                                        build_remote_page_command(&m_req, m_sw.clone());
                                    coord
                                        .remote_disambiguating_pending_gens
                                        .insert(disambig_key);
                                    coord.remote_pending_dispatch_pages.push_back((m_req, m_sw));
                                    coord.last_page_event_isolated = true;
                                    (
                                        None,
                                        Some((
                                            err_host.to_owned(),
                                            err_tid.to_owned(),
                                            confirm_dir,
                                            confirm_gen,
                                            confirm_cmd,
                                        )),
                                        None,
                                        None,
                                        true,
                                    )
                                } else {
                                    coord.last_page_event_isolated = true;
                                    (None, None, None, None, true)
                                }
                            } else {
                                if has_abandoned {
                                    let _ =
                                        coord.consume_abandoned_remote_in_flight(err_host, err_tid);
                                }
                                coord.clear_remote_duplicate_twins(err_host, err_tid);
                                let popped = coord.take_remote_in_flight_any_dir(err_host, err_tid);
                                if let Some((ref f, _)) = popped {
                                    coord.clear_remote_disambiguation_for_req(f);
                                }
                                let next_cmd = if popped.is_some()
                                    && !coord.is_read_isolated()
                                    && let Some((next_req, next_sw)) =
                                        coord.take_next_remote_queued_for(err_host, err_tid)
                                {
                                    coord
                                        .remote_pending_dispatch_pages
                                        .push_back((next_req.clone(), next_sw.clone()));
                                    Some(build_remote_page_command(&next_req, next_sw))
                                } else {
                                    None
                                };
                                (popped, None, None, next_cmd, false)
                            }
                        } else if let Some((popped_req, popped_sw)) =
                            coord.take_remote_disambiguating_pending(err_host, err_tid, None)
                        {
                            // Original request's error arrived while its confirmation read was
                            // still queued/unsent: prune that duplicate queued read and settle now.
                            if has_abandoned {
                                let _ = coord.consume_abandoned_remote_in_flight(err_host, err_tid);
                            }
                            coord.clear_remote_duplicate_twins(err_host, err_tid);
                            let prune = (
                                err_host.to_owned(),
                                err_tid.to_owned(),
                                popped_req.direction,
                                popped_req.cursor_seq,
                            );
                            let next_cmd = if !coord.is_read_isolated()
                                && let Some((next_req, next_sw)) =
                                    coord.take_next_remote_queued_for(err_host, err_tid)
                            {
                                coord
                                    .remote_pending_dispatch_pages
                                    .push_back((next_req.clone(), next_sw.clone()));
                                Some(build_remote_page_command(&next_req, next_sw))
                            } else {
                                None
                            };
                            (
                                Some((popped_req, popped_sw)),
                                None,
                                Some(prune),
                                next_cmd,
                                false,
                            )
                        } else {
                            if has_abandoned {
                                let _ = coord.consume_abandoned_remote_in_flight(err_host, err_tid);
                            } else if has_twin {
                                let _ = coord.consume_remote_duplicate_twin(err_host, err_tid);
                            }
                            coord.last_page_event_isolated = true;
                            (None, None, None, None, true)
                        }
                    };
                    if isolated {
                        suppress_page_error_toast = true;
                        suppress_isolated_page_observer = true;
                    }
                    if let Some((ph, pt, pdir, pcursor)) = prune_confirm_bp {
                        prune_remote_page_effects(ui, effects);
                        ui.pending_backpressure.borrow_mut().retain(|entry| {
                            !matches!(
                                &entry.command,
                                UiCommand::LoadRemoteTranscriptPage {
                                    host_id: h,
                                    thread_id: t,
                                    before_seq,
                                    after_seq,
                                    ..
                                } if h == &ph
                                    && t == &pt
                                    && match pdir {
                                        PageDirection::Older => *before_seq == Some(pcursor),
                                        PageDirection::Newer => *after_seq == Some(pcursor),
                                    }
                            )
                        });
                    }
                    if let Some((failed, sw_id)) = failed_remote {
                        effects.push(EffectRequest::EmitPageOutcome(failed_page_outcome(
                            &failed,
                            sw_id,
                            message.clone(),
                        )));
                    }
                    if let Some((chost, ctid, cdir, cgen, cmd)) = disambig_cmd {
                        effects.push(EffectRequest::DispatchRemoteDisambiguationConfirm {
                            host_id: chost,
                            thread_id: ctid,
                            direction: cdir,
                            generation: cgen,
                            command: Box::new(cmd),
                        });
                    }
                    if let Some(cmd) = next_remote_cmd {
                        effects.push(EffectRequest::DispatchCommand(Box::new(cmd)));
                    }
                }
            }
            if !suppress_page_error_toast {
                effects.push(EffectRequest::ShowToast {
                    tone: ToastTone::Error,
                    message: format!("{operation}: {message}"),
                    dedup_key: Some(format!("core-error:{operation}")),
                });
            }
        }
        CoreEvent::ShutdownComplete => {
            effects.push(EffectRequest::StopPump);
            dirty.app = true;
        }
    }

    if dirty.active_thread_changed {
        dirty.prompt_rail = true;
    }

    if !suppress_isolated_page_observer && let Some(ev) = observer_clone {
        effects.push(EffectRequest::NotifyObservers {
            event: Box::new(ev),
            transition: emitted_transition,
        });
    }
}

/// Immediately prunes any not-yet-dispatched remote page effects (both
/// `DispatchRemoteDisambiguationConfirm` and ordinary `DispatchCommand(LoadRemoteTranscriptPage)`)
/// whose backing slot in `PageCoordinatorState` has already been settled or drained (`G01`, `P1-1`, `P2-3`).
fn prune_remote_page_effects(ui: &UiStore, effects: &mut Vec<EffectRequest>) {
    let coord = ui.page_coordinator.borrow();
    effects.retain(|eff| match eff {
        EffectRequest::DispatchRemoteDisambiguationConfirm {
            host_id,
            thread_id,
            direction,
            generation,
            ..
        } => coord.has_remote_disambiguating_pending(host_id, thread_id, *direction, *generation),
        EffectRequest::DispatchCommand(cmd) => match &**cmd {
            UiCommand::LoadRemoteTranscriptPage {
                host_id,
                thread_id,
                before_seq,
                after_seq,
                ..
            } => {
                let (dir, cursor) =
                    super::dispatch::remote_page_direction_and_cursor(*before_seq, *after_seq);
                coord.has_remote_pending_slot(host_id, thread_id, dir, cursor)
            }
            _ => true,
        },
        _ => true,
    });
}

fn has_queued_read_backpressure(ui: &UiStore, meta: &ReadTrackMeta) -> bool {
    ui.pending_backpressure
        .borrow()
        .iter()
        .any(|e| e.read_track.as_ref() == Some(meta))
}

/// Non-destructively inspects newly listed remote threads on `(host_id, shared_workspace_id)`
/// when `InitialStateLoaded` or `RemoteHostThreadsLoaded` arrives (`R2-03`, `R5 §2.1`).
///
/// Iron law: list snapshots and paginated/filtered pages can surface older threads `U` that were
/// absent from page 0 `preexisting_remote_thread_ids`. Therefore this helper MUST NEVER clear
/// `ExpiredAwaitingVerification`, MUST NEVER `pop_front()` `unresolved_expired_remote_creates`,
/// and MUST NEVER mutate `reconciled_expired_remote_ids`, drafts, or active selection. It only
/// records a non-destructive verification reminder when a candidate thread appears, leaving
/// protection intact until explicit user confirmation (`finish_expired_pending_create_verification`
/// + `acknowledge_unresolved_remote_creates`), a matching `CoreEvent::Error`, or arrival
/// conservation on `RemoteThreadOpened`.
fn maybe_reconcile_expired_remote_create_from_model(ui: &UiStore) -> bool {
    let slot_candidate_key = {
        let slot = ui.pending_thread_create.borrow();
        if let Some(p) = slot.as_ref()
            && p.origin == PendingCreateOrigin::Remote
            && p.is_expired_awaiting_verification()
            && let Some(hid) = p.host_id.as_deref()
        {
            let sw_id = p.shared_workspace_id.as_deref().unwrap_or("");
            let model = ui.model.borrow();
            model
                .remote_host_states
                .get(hid)
                .is_some_and(|st| {
                    st.threads.iter().any(|t| {
                        t.shared_workspace_id == sw_id
                            && !p.preexisting_remote_thread_ids.contains(&t.thread_id)
                            && !ui.is_reconciled_expired_remote_id(hid, sw_id, &t.thread_id)
                    })
                })
                .then(|| (hid.to_owned(), sw_id.to_owned()))
        } else {
            None
        }
    };
    if let Some(key) = slot_candidate_key {
        let mut tr = ui.transient.borrow_mut();
        tr.last_submit_rejection = Some(
            "远端列表已加载到候选会话，已保留待核验保护；请核对侧栏后手动确认退出核验".to_owned(),
        );
        tr.remote_create_verification_notice = Some(key);
        return true;
    }

    let unresolved_candidate_key = {
        let model = ui.model.borrow();
        let unresolved = ui.unresolved_expired_remote_creates.borrow();
        unresolved.iter().find_map(|((hid, sw_id), queue)| {
            let front = queue.front()?;
            let st = model.remote_host_states.get(hid)?;
            st.threads
                .iter()
                .any(|t| {
                    t.shared_workspace_id == *sw_id
                        && !front.preexisting_remote_thread_ids.contains(&t.thread_id)
                        && !ui.is_reconciled_expired_remote_id(hid, sw_id, &t.thread_id)
                })
                .then(|| (hid.clone(), sw_id.clone()))
        })
    };
    if let Some(key) = unresolved_candidate_key {
        let mut tr = ui.transient.borrow_mut();
        if tr.last_submit_rejection.is_none() {
            tr.last_submit_rejection = Some(
                "远端列表出现未在创建前记录的候选会话，已保留防误认保护；请核对侧栏后手动确认无残留"
                    .to_owned(),
            );
            tr.remote_create_verification_notice = Some(key);
        }
        return true;
    }

    false
}

/// R2-04 deduplication-aware per-item strict monotonic guard before prepending an older
/// transcript page into `tid`.
fn is_older_page_monotonic_for_thread(
    ui: &UiStore,
    tid: &str,
    page: &workbench_core::model::TranscriptPage,
    matched_req: Option<&crate::store::ActivePageRequest>,
) -> bool {
    let model = ui.model.borrow();
    let cur_thread = model.threads.iter().find(|t| t.id == tid).or_else(|| {
        model
            .viewing_archived_thread
            .as_ref()
            .filter(|t| t.id == tid)
    });
    let Some(thr) = cur_thread else {
        return true;
    };
    if thr.transcript.is_empty() {
        return true;
    }
    let Some(cur_earliest) = thr.earliest_loaded_seq else {
        return true;
    };
    if let Some(req) = matched_req
        && req.cursor_seq < cur_earliest
    {
        return false;
    }
    if page.items.is_empty() {
        return match matched_req {
            Some(req) => {
                req.cursor_seq == cur_earliest && page.earliest_seq.is_none_or(|e| e < cur_earliest)
            }
            None => page.earliest_seq.is_some_and(|e| e < cur_earliest),
        };
    }
    let existing_ids: BTreeSet<&str> = thr.transcript.iter().map(|item| item.id()).collect();
    let mut saw_new_item = false;
    for seq_item in &page.items {
        if !existing_ids.contains(seq_item.item.id()) {
            saw_new_item = true;
            if seq_item.item_seq >= cur_earliest {
                return false;
            }
        }
    }
    if saw_new_item {
        true
    } else {
        page.earliest_seq.is_some_and(|e| e < cur_earliest)
    }
}

/// R2-04 deduplication-aware per-item strict monotonic guard before appending a newer
/// transcript page into `tid`.
fn is_newer_page_monotonic_for_thread(
    ui: &UiStore,
    tid: &str,
    page: &workbench_core::model::TranscriptPage,
    matched_req: Option<&crate::store::ActivePageRequest>,
) -> bool {
    let model = ui.model.borrow();
    let cur_thread = model.threads.iter().find(|t| t.id == tid).or_else(|| {
        model
            .viewing_archived_thread
            .as_ref()
            .filter(|t| t.id == tid)
    });
    let Some(thr) = cur_thread else {
        return true;
    };
    if thr.transcript.is_empty() {
        return true;
    }
    let Some(cur_latest) = thr.latest_loaded_seq else {
        return true;
    };
    if let Some(req) = matched_req
        && req.cursor_seq > cur_latest
    {
        return false;
    }
    if page.items.is_empty() {
        return match matched_req {
            Some(req) => {
                req.cursor_seq == cur_latest && page.latest_seq.is_none_or(|l| l > cur_latest)
            }
            None => page.latest_seq.is_some_and(|l| l > cur_latest),
        };
    }
    let existing_ids: BTreeSet<&str> = thr.transcript.iter().map(|item| item.id()).collect();
    let mut saw_new_item = false;
    for seq_item in &page.items {
        if !existing_ids.contains(seq_item.item.id()) {
            saw_new_item = true;
            if seq_item.item_seq <= cur_latest {
                return false;
            }
        }
    }
    if saw_new_item {
        true
    } else {
        page.latest_seq.is_some_and(|l| l > cur_latest)
    }
}

/// R2-04: when `ThreadSelected` or `ThreadTailPageLoaded` replaces `tid`'s transcript window,
/// invalidate any in-flight/pending `PageConsumer::Transcript` pagination request whose cursor no
/// longer matches the new window boundary and re-queue/re-dispatch it against the new window.
fn reconcile_transcript_pagination_on_window_replace(
    ui: &UiStore,
    tid: &str,
    effects: &mut Vec<EffectRequest>,
) {
    let (new_earliest, new_latest, has_older, has_newer) = {
        let model = ui.model.borrow();
        let thr = model.threads.iter().find(|t| t.id == tid).or_else(|| {
            model
                .viewing_archived_thread
                .as_ref()
                .filter(|t| t.id == tid)
        });
        match thr {
            Some(t) => (
                t.earliest_loaded_seq,
                t.latest_loaded_seq,
                t.has_older_history,
                t.has_newer_history,
            ),
            None => return,
        }
    };

    let mut cancelled_bp: Vec<ReadTrackMeta> = Vec::new();
    let mut to_dispatch: Vec<(UiCommand, ReadTrackMeta)> = Vec::new();
    let mut dropped_pages: Vec<crate::store::ActivePageRequest> = Vec::new();

    {
        let mut coord = ui.page_coordinator.borrow_mut();
        let coord = &mut *coord;

        // 1. Older direction
        let older_inflight_mismatch = coord.older_in_flight.as_ref().is_some_and(|req| {
            req.consumer == PageConsumer::Transcript
                && req.thread_id == tid
                && (new_earliest != Some(req.cursor_seq)
                    || req
                        .until_seq
                        .is_some_and(|target| new_earliest.is_some_and(|e| e <= target)))
        });
        let older_pending_mismatch = coord.older_pending_dispatch.as_ref().is_some_and(|req| {
            req.consumer == PageConsumer::Transcript
                && req.thread_id == tid
                && (new_earliest != Some(req.cursor_seq)
                    || req
                        .until_seq
                        .is_some_and(|target| new_earliest.is_some_and(|e| e <= target)))
        });
        if older_inflight_mismatch || older_pending_mismatch {
            let new_gen = coord.bump_generation(PageConsumer::Transcript, PageDirection::Older);
            coord.set_min_valid_generation(PageConsumer::Transcript, PageDirection::Older, new_gen);
            for queued in coord.extra_queued_older_transcript.iter_mut() {
                queued.generation = new_gen;
            }
            let (old_req, old_from_pending) = if older_pending_mismatch {
                let taken = coord
                    .older_pending_dispatch
                    .take()
                    .expect("checked older_pending_mismatch");
                cancelled_bp.push(ReadTrackMeta::Page {
                    consumer: PageConsumer::Transcript,
                    direction: PageDirection::Older,
                    generation: taken.generation,
                });
                (Some(taken), true)
            } else {
                (coord.older_in_flight.clone(), false)
            };
            let mut drop_older_head = false;
            if let Some(ref mut queued) = coord.queued_older_transcript {
                if queued.thread_id == tid {
                    if let Some(e) = new_earliest
                        && has_older
                        && queued.until_seq.is_none_or(|target| e > target)
                    {
                        queued.cursor_seq = e;
                        queued.generation = new_gen;
                    } else {
                        drop_older_head = true;
                    }
                } else {
                    queued.generation = new_gen;
                }
            }
            if drop_older_head {
                if let Some(dropped) = coord.queued_older_transcript.take() {
                    dropped_pages.push(dropped);
                }
                coord.queued_older_transcript = coord.extra_queued_older_transcript.pop_front();
            }
            if let Some(mut req) = old_req {
                if coord.queued_older_transcript.is_none()
                    && let Some(e) = new_earliest
                    && has_older
                    && req.until_seq.is_none_or(|target| e > target)
                {
                    req.cursor_seq = e;
                    req.generation = new_gen;
                    coord.queued_older_transcript = Some(req);
                } else if old_from_pending {
                    dropped_pages.push(req);
                }
            }
            if !coord.is_read_isolated()
                && coord.older_in_flight.is_none()
                && coord.older_pending_dispatch.is_none()
                && let Some(next) = coord.take_next_queued(PageDirection::Older)
            {
                let meta = ReadTrackMeta::Page {
                    consumer: next.consumer,
                    direction: next.direction,
                    generation: next.generation,
                };
                let cmd = build_page_command(&next);
                coord.older_pending_dispatch = Some(next);
                to_dispatch.push((cmd, meta));
            }
        } else if let Some(ref mut queued) = coord.queued_older_transcript
            && queued.thread_id == tid
            && let Some(e) = new_earliest
        {
            if queued.until_seq.is_some_and(|target| e <= target) {
                if let Some(dropped) = coord.queued_older_transcript.take() {
                    dropped_pages.push(dropped);
                }
                coord.queued_older_transcript = coord.extra_queued_older_transcript.pop_front();
            } else {
                queued.cursor_seq = e;
            }
        }

        // 2. Newer direction
        let newer_inflight_mismatch = coord.newer_in_flight.as_ref().is_some_and(|req| {
            req.consumer == PageConsumer::Transcript
                && req.thread_id == tid
                && (new_latest != Some(req.cursor_seq) || !has_newer)
        });
        let newer_pending_mismatch = coord.newer_pending_dispatch.as_ref().is_some_and(|req| {
            req.consumer == PageConsumer::Transcript
                && req.thread_id == tid
                && (new_latest != Some(req.cursor_seq) || !has_newer)
        });
        if newer_inflight_mismatch || newer_pending_mismatch {
            let new_gen = coord.bump_generation(PageConsumer::Transcript, PageDirection::Newer);
            coord.set_min_valid_generation(PageConsumer::Transcript, PageDirection::Newer, new_gen);
            for queued in coord.extra_queued_newer_transcript.iter_mut() {
                queued.generation = new_gen;
            }
            let (old_req, old_from_pending) = if newer_pending_mismatch {
                let taken = coord
                    .newer_pending_dispatch
                    .take()
                    .expect("checked newer_pending_mismatch");
                cancelled_bp.push(ReadTrackMeta::Page {
                    consumer: PageConsumer::Transcript,
                    direction: PageDirection::Newer,
                    generation: taken.generation,
                });
                (Some(taken), true)
            } else {
                (coord.newer_in_flight.clone(), false)
            };
            let mut drop_newer_head = false;
            if let Some(ref mut queued) = coord.queued_newer_transcript {
                if queued.thread_id == tid {
                    if let Some(l) = new_latest
                        && has_newer
                    {
                        queued.cursor_seq = l;
                        queued.generation = new_gen;
                    } else {
                        drop_newer_head = true;
                    }
                } else {
                    queued.generation = new_gen;
                }
            }
            if drop_newer_head {
                if let Some(dropped) = coord.queued_newer_transcript.take() {
                    dropped_pages.push(dropped);
                }
                coord.queued_newer_transcript = coord.extra_queued_newer_transcript.pop_front();
            }
            if let Some(mut req) = old_req {
                if coord.queued_newer_transcript.is_none()
                    && let Some(l) = new_latest
                    && has_newer
                {
                    req.cursor_seq = l;
                    req.generation = new_gen;
                    coord.queued_newer_transcript = Some(req);
                } else if old_from_pending {
                    dropped_pages.push(req);
                }
            }
            if !coord.is_read_isolated()
                && coord.newer_in_flight.is_none()
                && coord.newer_pending_dispatch.is_none()
                && let Some(next) = coord.take_next_queued(PageDirection::Newer)
            {
                let meta = ReadTrackMeta::Page {
                    consumer: next.consumer,
                    direction: next.direction,
                    generation: next.generation,
                };
                let cmd = build_page_command(&next);
                coord.newer_pending_dispatch = Some(next);
                to_dispatch.push((cmd, meta));
            }
        } else if let Some(ref mut queued) = coord.queued_newer_transcript
            && queued.thread_id == tid
            && let Some(l) = new_latest
        {
            if !has_newer && l >= queued.cursor_seq {
                if let Some(dropped) = coord.queued_newer_transcript.take() {
                    dropped_pages.push(dropped);
                }
                coord.queued_newer_transcript = coord.extra_queued_newer_transcript.pop_front();
            } else {
                queued.cursor_seq = l;
            }
        }

        *ui.active_page_request.borrow_mut() = coord
            .older_in_flight
            .clone()
            .or_else(|| coord.older_pending_dispatch.clone())
            .or_else(|| coord.newer_in_flight.clone())
            .or_else(|| coord.newer_pending_dispatch.clone());
    }

    if !cancelled_bp.is_empty() {
        ui.pending_backpressure.borrow_mut().retain(|entry| {
            entry
                .read_track
                .as_ref()
                .is_none_or(|meta| !cancelled_bp.contains(meta))
        });
    }
    for dropped in dropped_pages {
        effects.push(EffectRequest::EmitPageOutcome(failed_page_outcome(
            &dropped,
            None,
            "会话窗口已刷新，待派发分页请求已结束",
        )));
    }
    for (cmd, meta) in to_dispatch {
        effects.push(EffectRequest::DispatchTrackedRead {
            command: Box::new(cmd),
            read_track: meta,
        });
    }
}

/// R2-06: reconciles all remote views, drafts, selection targets, open tabs, closed-tab undo
/// stack, preferences, tracked remote opens, and queued backpressured navigation against the
/// authoritative paired-peer table stored in `ui.model.paired_peers` (including when that table
/// is authoritatively empty!). Always clears stale invalid remote views while preserving any
/// valid in-flight `latest_selection`.
fn reconcile_authoritative_paired_peers(
    ui: &UiStore,
    dirty: &mut DirtyFlags,
    effects: &mut Vec<EffectRequest>,
) {
    ui.paired_peers_authoritative.set(true);
    let (
        prev_workspace,
        invalid_hosts,
        should_converge,
        invalid_active_remote,
        invalid_draft_remote,
    ) = {
        let model = ui.model.borrow();
        let is_valid_host = |host_id: &str| {
            model
                .paired_peers
                .iter()
                .any(|p| p.host_id == host_id && !p.revoked)
        };
        let ws = model
            .active_thread()
            .map(|t| t.workspace_id.clone())
            .unwrap_or_else(|| model.active_workspace_id.clone());
        let mut hosts = BTreeSet::new();

        let active_remote = model
            .active_remote_thread
            .as_ref()
            .filter(|v| !is_valid_host(&v.host_id))
            .map(|v| {
                hosts.insert(v.host_id.clone());
                (v.host_id.clone(), v.summary.thread_id.clone())
            });
        let draft_remote = model.remote_new_thread_draft.as_ref().is_some_and(|d| {
            if !is_valid_host(&d.host_id) {
                hosts.insert(d.host_id.clone());
                true
            } else {
                false
            }
        });
        let latest_selection_validity =
            ui.latest_selection.borrow().as_ref().map(|sel| match sel {
                LatestSelectionTarget::Thread {
                    host_id: Some(h), ..
                }
                | LatestSelectionTarget::NewThread {
                    host_id: Some(h), ..
                } => {
                    if !is_valid_host(h) {
                        hosts.insert(h.clone());
                        false
                    } else {
                        true
                    }
                }
                LatestSelectionTarget::Thread {
                    host_id: None,
                    thread_id,
                    ..
                } => !model.is_thread_archived(thread_id),
                LatestSelectionTarget::NewThread { host_id: None, .. } => true,
            });
        let tabs = ui.session_tabs.borrow();
        for key in tabs.tabs.iter().chain(tabs.closed_stack.iter()) {
            if let Some(rest) = key.strip_prefix("remote:")
                && let Some((h, _)) = rest.split_once(':')
                && !is_valid_host(h)
            {
                hosts.insert(h.to_owned());
            }
        }
        let tab_invalid = tabs
            .active_tab
            .as_deref()
            .and_then(|k| k.strip_prefix("remote:"))
            .and_then(|rest| rest.split_once(':'))
            .is_some_and(|(h, _)| {
                if !is_valid_host(h) {
                    hosts.insert(h.to_owned());
                    true
                } else {
                    false
                }
            });
        for (h, _) in ui.in_flight_remote_opens.borrow().iter() {
            if !is_valid_host(h) {
                hosts.insert(h.clone());
            }
        }
        for (h, _) in ui.accepted_remote_opens.borrow().keys() {
            if !is_valid_host(h) {
                hosts.insert(h.clone());
            }
        }
        for (h, _) in ui.backpressured_remote_opens.borrow().keys() {
            if !is_valid_host(h) {
                hosts.insert(h.clone());
            }
        }
        for (h, _) in ui.pending_effect_remote_opens.borrow().keys() {
            if !is_valid_host(h) {
                hosts.insert(h.clone());
            }
        }
        for (h, _) in ui.opened_unclosed_streams.borrow().keys() {
            if !is_valid_host(h) {
                hosts.insert(h.clone());
            }
        }
        for (h, _) in ui.evicted_remote_open_keys.borrow().iter() {
            if !is_valid_host(h) {
                hosts.insert(h.clone());
            }
        }
        for (h, _) in ui.uncertain_opened_streams.borrow().iter() {
            if !is_valid_host(h) {
                hosts.insert(h.clone());
            }
        }
        let has_valid_model_active = model
            .remote_new_thread_draft
            .as_ref()
            .is_some_and(|d| is_valid_host(&d.host_id))
            || model
                .active_remote_thread
                .as_ref()
                .is_some_and(|v| is_valid_host(&v.host_id))
            || model.active_thread_id.is_some();
        let should_converge = match latest_selection_validity {
            Some(true) => false,
            Some(false) => true,
            None => {
                active_remote.is_some() || draft_remote || (tab_invalid && !has_valid_model_active)
            }
        };
        (
            ws,
            hosts.into_iter().collect::<Vec<String>>(),
            should_converge,
            active_remote,
            draft_remote,
        )
    };

    let cleared_active_remote = invalid_active_remote.is_some();
    if !invalid_hosts.is_empty() {
        {
            let mut model = ui.model.borrow_mut();
            if model
                .active_remote_thread
                .as_ref()
                .is_some_and(|v| invalid_hosts.iter().any(|h| h == &v.host_id))
            {
                model.active_remote_thread = None;
            }
            if model
                .remote_new_thread_draft
                .as_ref()
                .is_some_and(|d| invalid_hosts.iter().any(|h| h == &d.host_id))
            {
                model.remote_new_thread_draft = None;
            }
        }
        if let Some((host, tid)) = invalid_active_remote {
            dirty.mark_dispose_thread(Origin::Remote { host }, tid);
            dirty.evict_non_resident_rows = true;
            dirty.workspace = true;
            dirty.composer = true;
            dirty.active_thread_changed = true;
        }
        if invalid_draft_remote {
            dirty.composer = true;
            dirty.workspace = true;
        }
        ui.clear_remote_opens_for_hosts(&invalid_hosts);
        for (req, sw_id) in
            drain_remote_pages_for_hosts_and_prune_backpressure(ui, &invalid_hosts, false)
        {
            effects.push(EffectRequest::EmitPageOutcome(failed_page_outcome(
                &req,
                sw_id,
                "远端主机已移除或吊销，历史分页已取消",
            )));
        }
        prune_remote_page_effects(ui, effects);
        if ui.remove_remote_hosts_from_session_tabs_authoritative(&invalid_hosts) {
            dirty.session_tabs = true;
        }
        for host in &invalid_hosts {
            let prefix = format!("remote:{host}:");
            let _ = clear_unread_prefix_preference(&prefix);
        }
        let _ = ui.sync_preferences_from_authoritative();
    }
    if cleared_active_remote || should_converge {
        effects.push(EffectRequest::ClearRemoteStreamScope);
    }
    if should_converge {
        converge_active_target_after_removal(
            ui,
            &prev_workspace,
            &BTreeSet::new(),
            &invalid_hosts,
            dirty,
            effects,
        );
    }
    let _ = super::dispatch::prune_invalid_navigation_backpressure(ui);
}

#[derive(Debug, Clone)]
enum ConvergedTarget {
    Local {
        tab_key: String,
        thread_id: String,
    },
    Remote {
        tab_key: String,
        host_id: String,
        thread_id: String,
    },
    BlankNewThread,
}

/// Converges `UiPreferences`, `SessionTabs`, `WorkbenchStore`, `latest_selection`, recovery
/// target, and at-most-one transcript body load onto ONE single valid successor target after
/// archiving an active local thread or revoking/removing an active remote peer (`R2-06`).
fn converge_active_target_after_removal(
    ui: &UiStore,
    prev_workspace: &str,
    archived_local_ids: &BTreeSet<&str>,
    removed_remote_hosts: &[String],
    dirty: &mut DirtyFlags,
    effects: &mut Vec<EffectRequest>,
) {
    let candidate_keys: Vec<String> = {
        let tabs = ui.session_tabs.borrow();
        let mut keys = Vec::with_capacity(tabs.tabs.len() + 1);
        if let Some(active) = tabs.active_tab.as_ref() {
            keys.push(active.clone());
        }
        for key in &tabs.tabs {
            if !keys.iter().any(|k| k == key) {
                keys.push(key.clone());
            }
        }
        keys
    };

    let chosen = {
        let model = ui.model.borrow();
        candidate_keys
            .into_iter()
            .find_map(|key| {
                if let Some(local_id) = key.strip_prefix("local:") {
                    // P2-05: any persisted local tab not in `archived_local_ids` or
                    // `model.archived_threads` is eligible (even if not yet hydrated/resident;
                    // the branch below dispatches 1 `SelectThread` when unloaded).
                    let not_archived = !local_id.is_empty()
                        && !archived_local_ids.contains(local_id)
                        && !model.is_thread_archived(local_id);
                    if not_archived {
                        let thread_id = local_id.to_owned();
                        Some(ConvergedTarget::Local {
                            tab_key: key,
                            thread_id,
                        })
                    } else {
                        None
                    }
                } else if let Some(rest) = key.strip_prefix("remote:")
                    && let Some((host_id, thread_id)) = rest.split_once(':')
                {
                    let not_removed_host = !host_id.is_empty()
                        && !thread_id.is_empty()
                        && !removed_remote_hosts.iter().any(|h| h == host_id);
                    // P2-05 / R2-06: allow remote tabs before authoritative paired peers load;
                    // once authoritative, require an explicit non-revoked peer record!
                    let peer_valid = not_removed_host
                        && (!ui.paired_peers_authoritative.get()
                            || model
                                .paired_peers
                                .iter()
                                .any(|p| p.host_id == host_id && !p.revoked));
                    if peer_valid {
                        let host_id = host_id.to_owned();
                        let thread_id = thread_id.to_owned();
                        Some(ConvergedTarget::Remote {
                            tab_key: key,
                            host_id,
                            thread_id,
                        })
                    } else {
                        None
                    }
                } else {
                    None
                }
            })
            .unwrap_or(ConvergedTarget::BlankNewThread)
    };

    ui.page_coordinator
        .borrow_mut()
        .invalidate_consumer(PageConsumer::Transcript);
    let _ = ui.clear_pending_preflight_review();

    match chosen {
        ConvergedTarget::Local { tab_key, thread_id } => {
            ui.set_session_tab_active_authoritative(Some(tab_key));
            let needs_load = {
                let mut model = ui.model.borrow_mut();
                // Inspect resident status BEFORE `select_thread`, because in non-persistence mode
                // `select_thread` flips `transcript_loaded = true` even for an empty transcript;
                // also treat unhydrated off-page threads (not yet in `model.threads`) as unloaded!
                let unloaded = model
                    .threads
                    .iter()
                    .find(|t| t.id == thread_id)
                    .is_none_or(|t| !t.transcript_loaded);
                if !model.select_thread(&thread_id, None) {
                    model.active_thread_id = Some(thread_id.clone());
                    model.active_remote_thread = None;
                    model.remote_new_thread_draft = None;
                }
                unloaded
            };
            let next_gen = ui.next_request_generation();
            *ui.latest_selection.borrow_mut() = Some(LatestSelectionTarget::Thread {
                host_id: None,
                shared_workspace_id: None,
                thread_id: thread_id.clone(),
                target_local_seq: None,
                generation: next_gen,
            });
            ui.clear_reopening_remote_without_selection();
            ui.notify_recovery_target(Some(thread_id.clone()), None, None);
            effects.push(EffectRequest::ClearRemoteStreamScope);
            if needs_load {
                effects.push(EffectRequest::DispatchCommand(Box::new(
                    UiCommand::SelectThread {
                        thread_id: thread_id.clone(),
                        tail_limit: DEFAULT_TRANSCRIPT_PAGE_SIZE,
                    },
                )));
            }
            dirty.mark_thread_list_rebuild(Origin::Local, thread_id);
            dirty.evict_non_resident_rows = true;
            dirty.composer = true;
            dirty.workspace = true;
            dirty.prompt_rail = true;
            dirty.session_tabs = true;
            dirty.active_thread_changed = true;
        }
        ConvergedTarget::Remote {
            tab_key,
            host_id,
            thread_id,
        } => {
            ui.set_session_tab_active_authoritative(Some(tab_key));
            let already_resident = {
                let mut model = ui.model.borrow_mut();
                let resident = model
                    .active_remote_thread
                    .as_ref()
                    .is_some_and(|v| v.host_id == host_id && v.summary.thread_id == thread_id);
                if !resident {
                    model.active_thread_id = None;
                    model.active_remote_thread = None;
                    model.remote_new_thread_draft = None;
                }
                resident
            };
            let next_gen = ui.next_request_generation();
            *ui.latest_selection.borrow_mut() = Some(LatestSelectionTarget::Thread {
                host_id: Some(host_id.clone()),
                shared_workspace_id: None,
                thread_id: thread_id.clone(),
                target_local_seq: None,
                generation: next_gen,
            });
            ui.clear_reopening_remote_without_selection();
            ui.notify_recovery_target(None, None, Some((host_id.clone(), thread_id.clone(), None)));
            if !already_resident {
                ui.record_pending_effect_remote_open(host_id.clone(), thread_id.clone());
                effects.push(EffectRequest::DispatchCommand(Box::new(
                    UiCommand::OpenRemoteThread {
                        host_id,
                        thread_id,
                        shared_workspace_id: None,
                        tail_limit: DEFAULT_TRANSCRIPT_PAGE_SIZE,
                        stream_queue_capacity: None,
                    },
                )));
            }
            dirty.evict_non_resident_rows = true;
            dirty.composer = true;
            dirty.workspace = true;
            dirty.session_tabs = true;
            dirty.active_thread_changed = true;
        }
        ConvergedTarget::BlankNewThread => {
            ui.set_session_tab_active_authoritative(None);
            {
                let mut model = ui.model.borrow_mut();
                let ws_opt = (!prev_workspace.is_empty()).then_some(prev_workspace);
                model.start_new_thread(ws_opt);
            }
            let next_gen = ui.next_request_generation();
            *ui.latest_selection.borrow_mut() = Some(LatestSelectionTarget::NewThread {
                generation: next_gen,
                host_id: None,
                shared_workspace_id: None,
            });
            ui.clear_reopening_remote_without_selection();
            ui.notify_recovery_target(None, None, None);
            effects.push(EffectRequest::ClearRemoteStreamScope);
            dirty.evict_non_resident_rows = true;
            dirty.composer = true;
            dirty.workspace = true;
            dirty.session_tabs = true;
            dirty.active_thread_changed = true;
        }
    }
}

/// Loads the transcript body for a valid persisted active session tab once after initial state
/// (and off-page hydration if needed) completes, mirroring GPUI `crates/app/src/layout/mod.rs:1561-1594`
/// while preserving blank new-thread startup mode (`R2-06`).
fn maybe_schedule_startup_active_tab_load(ui: &UiStore, effects: &mut Vec<EffectRequest>) {
    if *ui.startup_active_tab_loaded.borrow() || *ui.start_in_new_thread_mode.borrow() {
        return;
    }
    if ui.latest_selection.borrow().is_some() {
        *ui.startup_active_tab_loaded.borrow_mut() = true;
        return;
    }
    let already_has_active = {
        let model = ui.model.borrow();
        model.active_thread_id.is_some() || model.active_remote_thread.is_some()
    };
    if already_has_active {
        *ui.startup_active_tab_loaded.borrow_mut() = true;
        return;
    }
    let Some(active_tab) = ui.session_tabs.borrow().active_tab.clone() else {
        *ui.startup_active_tab_loaded.borrow_mut() = true;
        return;
    };

    if let Some(local_id) = active_tab.strip_prefix("local:") {
        let exists = {
            let model = ui.model.borrow();
            model
                .threads
                .iter()
                .any(|t| t.id == local_id && !model.is_thread_archived(&t.id))
        };
        if exists {
            *ui.startup_active_tab_loaded.borrow_mut() = true;
            let next_gen = ui.next_request_generation();
            *ui.latest_selection.borrow_mut() = Some(LatestSelectionTarget::Thread {
                host_id: None,
                shared_workspace_id: None,
                thread_id: local_id.to_owned(),
                target_local_seq: None,
                generation: next_gen,
            });
            ui.clear_reopening_remote_without_selection();
            let _ = super::dispatch::prune_invalid_navigation_backpressure(ui);
            effects.push(EffectRequest::DispatchCommand(Box::new(
                UiCommand::SelectThread {
                    thread_id: local_id.to_owned(),
                    tail_limit: DEFAULT_TRANSCRIPT_PAGE_SIZE,
                },
            )));
        }
    } else if let Some(rest) = active_tab.strip_prefix("remote:")
        && let Some((host_id, thread_id)) = rest.split_once(':')
    {
        let peer_valid = {
            let model = ui.model.borrow();
            model
                .paired_peers
                .iter()
                .any(|p| p.host_id == host_id && !p.revoked)
        };
        if peer_valid {
            *ui.startup_active_tab_loaded.borrow_mut() = true;
            let next_gen = ui.next_request_generation();
            *ui.latest_selection.borrow_mut() = Some(LatestSelectionTarget::Thread {
                host_id: Some(host_id.to_owned()),
                shared_workspace_id: None,
                thread_id: thread_id.to_owned(),
                target_local_seq: None,
                generation: next_gen,
            });
            ui.clear_reopening_remote_without_selection();
            let _ = super::dispatch::prune_invalid_navigation_backpressure(ui);
            ui.record_pending_effect_remote_open(host_id.to_owned(), thread_id.to_owned());
            effects.push(EffectRequest::DispatchCommand(Box::new(
                UiCommand::OpenRemoteThread {
                    host_id: host_id.to_owned(),
                    thread_id: thread_id.to_owned(),
                    shared_workspace_id: None,
                    tail_limit: DEFAULT_TRANSCRIPT_PAGE_SIZE,
                    stream_queue_capacity: None,
                },
            )));
        }
    }
}

/// Evaluates the one-shot cold-start `vw >= 1560 && has_pending` right-panel auto-open (`F7`).
fn maybe_apply_cold_start_right_panel(
    ui: &UiStore,
    has_pending_interactions: bool,
    dirty: &mut DirtyFlags,
) {
    let mut checked = ui.cold_start_auto_open_checked.borrow_mut();
    if *checked {
        return;
    }
    *checked = true;
    let vw = ui.signals.viewport_width.get_untracked();
    let user_override = ui.layout.borrow().right_panel_user_open;
    if should_auto_open_right_on_cold_start(vw, has_pending_interactions, user_override) {
        ui.layout.borrow_mut().ensure_right_panel_visible(vw);
        ui.signals.right_panel_open.set(true);
        dirty.workspace = true;
    }
}

fn remote_update_item_id(update: &RemoteThreadViewUpdate) -> Option<&str> {
    match update {
        RemoteThreadViewUpdate::StreamTextDelta { item_id, .. }
        | RemoteThreadViewUpdate::ReasoningDelta { item_id, .. }
        | RemoteThreadViewUpdate::ToolOutputDelta { item_id, .. } => Some(item_id.as_str()),
        RemoteThreadViewUpdate::TranscriptItemAppended { item }
        | RemoteThreadViewUpdate::TranscriptItemUpserted { item } => Some(item.item.id()),
        _ => None,
    }
}

/// Applies non-pump UI effects (Toast with expiry timer, Stage 2 observers) after signals commit.
pub fn apply_ui_effect_immediate(ui: &UiStore, effect: EffectRequest) {
    match effect {
        EffectRequest::ShowToast {
            tone,
            message,
            dedup_key,
        } => {
            let now = Instant::now();
            let id = if let Some(key) = dedup_key {
                ui.toast
                    .borrow_mut()
                    .show_deduped(key, tone, message, TOAST_DEFAULT_DURATION, now)
            } else {
                ui.toast.borrow_mut().show(tone, message)
            };
            ui.signals.toast_action.set(None);
            ui.schedule_toast_expiry(id, TOAST_DEFAULT_DURATION);
            let next = ui.signals.toast_rev.get_untracked().saturating_add(1);
            ui.signals.toast_rev.set(next);
        }
        EffectRequest::DispatchCommand(cmd) => {
            let allow = match &*cmd {
                UiCommand::LoadRemoteTranscriptPage {
                    host_id,
                    thread_id,
                    before_seq,
                    after_seq,
                    ..
                } => {
                    let (dir, cursor) =
                        super::dispatch::remote_page_direction_and_cursor(*before_seq, *after_seq);
                    ui.page_coordinator
                        .borrow()
                        .has_remote_pending_slot(host_id, thread_id, dir, cursor)
                }
                _ => true,
            };
            if allow {
                let _ = super::dispatch::dispatch_core_command(ui, *cmd);
            }
        }
        EffectRequest::DispatchRemoteDisambiguationConfirm {
            host_id,
            thread_id,
            direction,
            generation,
            command,
        } => {
            let still_pending = ui
                .page_coordinator
                .borrow()
                .has_remote_disambiguating_pending(&host_id, &thread_id, direction, generation);
            if still_pending {
                let _ = super::dispatch::dispatch_core_command(ui, *command);
            }
        }
        EffectRequest::DispatchTrackedRead {
            command,
            read_track,
        } => {
            let _ = super::dispatch::dispatch_tracked_read_command(ui, *command, read_track);
        }
        EffectRequest::EmitPageOutcome(notice) => {
            ui.page_outcomes.notify(ui, &notice);
        }
        EffectRequest::SolicitInteractionReconcile {
            ticket,
            local_thread_ids,
            remote_targets,
        } => {
            dispatch_solicited_interaction_reconcile(ui, ticket, local_thread_ids, remote_targets);
        }
        EffectRequest::PumpSerializedRemoteInteraction { host_id, thread_id } => {
            super::dispatch::pump_next_serialized_remote_interaction(ui, &host_id, &thread_id);
        }
        EffectRequest::NotifyObservers { event, transition } => {
            if let Some(rec) = transition {
                ui.transient.borrow_mut().last_thread_transition = Some(rec);
            }
            ui.event_observers.notify(ui, &event);
        }
        _ => {}
    }
}
