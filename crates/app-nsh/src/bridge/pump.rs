//! Single-consumer 60 tok/s event pump and native tray event pump (`WO-200 §6.2–§6.3`, `F1`, `F3`, `F4`, `F8`).
//!
//! - Sleeps strictly on `rx.recv_async().await` when idle (zero polling, zero idle redraw).
//! - Applies the 128-frame / 2 ms budget **including reduction time**, keeping any unprocessed
//!   frames at the front of the local FIFO and yielding via a short `timer` (works even when hidden, `F8`).
//! - Unifies [`RenderLatencySample`] recording across coalesced, forced-boundary, and tail-timer
//!   flushes (`F8`).
//! - Uses `Weak<UiStore>` for `pump_flush_hook` / `backpressure_retry_hook` / `recovery_target_hook`
//!   and spawns timers under `ui.app_owner` (`F3`).
//! - Validates recovery command generations before queueing and before dispatch, discarding stale
//!   generations whenever a newer `Lagged` frame arrives (`F4`).
//! - Arms a one-shot initial-snapshot timeout watchdog checking `core.is_running()` (`F4`).

use std::cell::RefCell;
use std::collections::VecDeque;
use std::rc::Rc;
use std::time::{Duration, Instant};

use nsh_core::prelude::*;
use workbench_core::command::{CoreEvent, SequencedEvent, UiCommand};
use workbench_core::control::{EventSubscription, SubscriberFrame};
use workbench_core::model::DEFAULT_THREAD_SEARCH_PAGE_SIZE;
use workbench_core::peer::RemoteThreadViewUpdate;

use crate::contracts::{
    LatencyContentKey, LatencyFlushKind, LatencyPresentState, RenderLatencySample, UiIntent,
    lookup_replay_enqueued_at, record_render_latency,
};
use crate::store::{
    DirtyFlags, LatestSelectionTarget, Origin, PageDirection, ReadTrackMeta, UiStore,
};
use crate::theme::{TOAST_DEFAULT_DURATION, ToastTone};
use crate::window::TrayCommand;

use super::dispatch::{
    build_page_command, check_pending_thread_create_timeout, dispatch_core_command,
    dispatch_recovery_command, dispatch_solicited_interaction_reconcile,
    dispatch_tracked_read_command, fail_all_reads_on_disconnect,
    fail_only_queued_import_and_approvals_on_channel_closed,
    fail_reads_on_unconfirmed_recovery_abort, failed_page_outcome, handle_intent,
    mark_pending_thread_create_uncertain_on_recovery, notify_failed_pages,
    retry_backpressured_commands,
};
use super::ingress::{CoreIngress, INITIAL_SNAPSHOT_TIMEOUT, build_startup_commands_with_options};
use super::recovery::{
    RecoveryCommand, RecoveryCoordinator, RecoveryEventDisposition, RecoveryStage, RecoveryTarget,
    SeqCheck, SequenceTracker,
};
use super::reducer::{
    EffectRequest, StreamFlushOutcome, apply_local_stream_flush, apply_remote_stream_flush,
    apply_ui_effect_immediate, reduce,
};
use super::stream::{LocalStreamCoalescer, RemoteStreamBatchState, StreamDeltaKind};

/// Maximum frames processed per single pump turn before yielding to the NSH engine.
pub const PUMP_MAX_BATCH_FRAMES: usize = 128;
/// Soft time budget per pump turn (~2 ms including reduction time per `WO-200 §6.2`, `F8`).
pub const PUMP_BATCH_BUDGET: Duration = Duration::from_millis(2);
/// Short yield interval when more frames remain queued after hitting the batch budget.
pub const PUMP_YIELD_DELAY: Duration = Duration::from_millis(1);
/// One-shot retry delay for backpressured commands (`P1-6`).
pub const BACKPRESSURE_RETRY_DELAY: Duration = Duration::from_millis(50);

/// Deterministic core pump engine shared by the live NSH async task and unit tests.
pub struct PumpDriver {
    pub tracker: SequenceTracker,
    pub recovery: RecoveryCoordinator,
    pub local_stream: LocalStreamCoalescer,
    pub remote_stream: RemoteStreamBatchState,
    pub stopped: bool,
    epoch_start: Instant,
    tail_timer_generation: u64,
}

impl Default for PumpDriver {
    fn default() -> Self {
        Self::new()
    }
}

impl PumpDriver {
    pub fn new() -> Self {
        Self {
            tracker: SequenceTracker::new(),
            recovery: RecoveryCoordinator::default(),
            local_stream: LocalStreamCoalescer::default(),
            remote_stream: RemoteStreamBatchState::default(),
            stopped: false,
            epoch_start: Instant::now(),
            tail_timer_generation: 0,
        }
    }

    /// Applies any user target change buffered during a transient `RefCell` borrow conflict (`R2-05`).
    pub fn flush_pending_recovery_target(&mut self, ui: &UiStore) {
        if let Some(target) = ui.take_pending_recovery_target() {
            self.recovery.update_user_target(
                target.local_thread,
                target.target_local_seq,
                target.remote_thread,
            );
        }
    }

    /// Synchronizes any `pending_recovery_target` emitted during the current batch, immediately
    /// pruning invalidated old-target commands from `outcome` and `effects`, deduplicating plain
    /// vs recovery loads, and ensuring `AwaitingActiveThreadReload` either completes cleanly for
    /// resident/empty targets or emits strictly ONE reload command for unloaded successors (`R2-06`).
    pub fn consume_pending_recovery_target_in_batch(
        &mut self,
        ui: &UiStore,
        effects: &mut Vec<EffectRequest>,
        outcome: &mut PumpStepOutcome,
    ) {
        while let Some(target) = ui.take_pending_recovery_target() {
            let (new_local, new_local_seq, new_remote) = (
                target.local_thread,
                target.target_local_seq,
                target.remote_thread,
            );
            let (prev_local, prev_local_seq, prev_remote) = match &self.recovery.stage {
                RecoveryStage::AwaitingActiveThreadReload {
                    target_local_thread,
                    target_local_seq,
                    target_remote,
                    ..
                } => (
                    target_local_thread.clone(),
                    *target_local_seq,
                    target_remote.clone(),
                ),
                _ => (None, None, None),
            };
            let target_changed = prev_local != new_local
                || prev_local_seq != new_local_seq
                || prev_remote != new_remote;
            let recovery_len_before = outcome.recovery_commands.len();
            let post_ack_len_before = outcome.post_ack_commands.len();

            self.recovery
                .update_user_target(new_local.clone(), new_local_seq, new_remote.clone());
            outcome
                .recovery_commands
                .retain(|rcmd| self.recovery.is_command_valid(rcmd));
            outcome
                .post_ack_commands
                .retain(|rcmd| self.recovery.is_command_valid(rcmd));
            let pruned_old_recovery = outcome.recovery_commands.len() < recovery_len_before
                || outcome.post_ack_commands.len() < post_ack_len_before;
            prune_stale_target_commands(
                ui,
                effects,
                &mut outcome.commands,
                &mut outcome.command_read_metas,
                new_local.as_deref(),
                new_remote
                    .as_ref()
                    .map(|(h, t, _)| (h.as_str(), t.as_str())),
            );

            if matches!(
                self.recovery.stage,
                RecoveryStage::AwaitingActiveThreadReload { .. }
            ) {
                if let Some(ref tid) = new_local
                    && new_remote.is_none()
                {
                    let had_plain_load = take_plain_local_load(
                        tid,
                        effects,
                        &mut outcome.commands,
                        &mut outcome.command_read_metas,
                    );
                    let already_in_recovery = outcome
                        .recovery_commands
                        .iter()
                        .any(|rc| matches!(&rc.target, RecoveryTarget::LocalThread(t) if t == tid));
                    // R2-06 P2-2: only complete/re-issue when the recovery target genuinely
                    // changed, an old recovery command was pruned, or reducer emitted a plain
                    // load — preventing same-target duplicate notifications from prematurely
                    // finishing an accepted reload or issuing a duplicate command.
                    if had_plain_load {
                        if !already_in_recovery
                            && let Some(rcmd) = self.recovery.build_active_reload_command()
                        {
                            outcome.recovery_commands.push(rcmd);
                        }
                    } else if (target_changed || pruned_old_recovery) && !already_in_recovery {
                        let is_resident = ui
                            .model
                            .borrow()
                            .threads
                            .iter()
                            .find(|t| t.id == *tid)
                            .is_some_and(|t| t.transcript_loaded);
                        if is_resident {
                            let _ = self.recovery.complete_active_reload_already_resident();
                        } else if let Some(rcmd) = self.recovery.build_active_reload_command() {
                            outcome.recovery_commands.push(rcmd);
                        }
                    }
                } else if let Some((ref hid, ref tid, _)) = new_remote {
                    let had_plain_load = take_plain_remote_load(
                        ui,
                        hid,
                        tid,
                        effects,
                        &mut outcome.commands,
                        &mut outcome.command_read_metas,
                    );
                    let already_in_recovery = outcome.recovery_commands.iter().any(|rc| {
                        matches!(
                            &rc.target,
                            RecoveryTarget::RemoteThread { host_id, thread_id }
                                if host_id == hid && thread_id == tid
                        )
                    });
                    if had_plain_load {
                        if !already_in_recovery
                            && let Some(rcmd) = self.recovery.build_active_reload_command()
                        {
                            outcome.recovery_commands.push(rcmd);
                        }
                    } else if (target_changed || pruned_old_recovery) && !already_in_recovery {
                        let is_resident = ui
                            .model
                            .borrow()
                            .active_remote_thread
                            .as_ref()
                            .is_some_and(|v| v.host_id == *hid && v.summary.thread_id == *tid);
                        if is_resident {
                            let _ = self.recovery.complete_active_reload_already_resident();
                        } else if let Some(rcmd) = self.recovery.build_active_reload_command() {
                            outcome.recovery_commands.push(rcmd);
                        }
                    }
                }
            }
        }

        dedup_plain_loads_covered_by_recovery(
            ui,
            &outcome.recovery_commands,
            effects,
            &mut outcome.commands,
            &mut outcome.command_read_metas,
        );
        // R2-06: if recovery is currently in `AwaitingPinnedHydration` and already scheduled to
        // reload a converged local successor `tid` right after `PinnedThreadsHydrated`, absorb any
        // plain `SelectThread(tid)` emitted during `InitialStateLoaded` so `tid` is loaded
        // strictly ONCE (never once plain + once recovery across two batches!).
        if matches!(
            self.recovery.stage,
            RecoveryStage::AwaitingPinnedHydration { .. }
        ) && let Some(tid) = self.recovery.pending_local_reload_thread()
        {
            let _ = take_plain_local_load(
                tid,
                effects,
                &mut outcome.commands,
                &mut outcome.command_read_metas,
            );
        }
        sync_deferred_page_reload_and_promote(ui, &self.recovery, outcome);
    }

    /// Evaluates the active recovery stage's bounded deadline (`R2-05`). If timed out, lifts
    /// isolation, marks unaligned targets `NeedsPageReload`, fails any fenced read requests while
    /// preserving `unconfirmed_live_channel_lag` when no snapshot was confirmed (`R2-04`), sets
    /// `recovery_error`, and shows Toast.
    pub fn check_recovery_timeout(&mut self, ui: &UiStore, now: Instant) -> Option<String> {
        let isolated = self.recovery.isolated_targets();
        let err = self.recovery.check_stage_timeout(now)?;
        fail_fenced_reads_on_recovery_abort(ui, "RecoveryTimeout", &err);
        let mut dirty = DirtyFlags::default();
        mark_isolated_targets_needs_reload(ui, isolated, &mut dirty);
        ui.signals.recovery_error.set(Some(err.clone()));
        let id = ui.toast.borrow_mut().show_deduped(
            "recovery-stage-timeout",
            ToastTone::Error,
            err.clone(),
            TOAST_DEFAULT_DURATION,
            now,
        );
        ui.signals.toast_action.set(None);
        ui.schedule_toast_expiry(id, TOAST_DEFAULT_DURATION);
        dirty.app = true;
        dirty.toast = true;
        ui.commit_dirty(&dirty);
        Some(err)
    }

    /// Handles closure of the Core event subscription channel regardless of whether recovery is
    /// currently active or `Idle`, unconditionally failing and draining all Search/Page readers
    /// (`R2-04`, `B02`), cancelling unaccepted queued import/approval writes, unlocking accepted
    /// in-flight imports/approvals as outcome-uncertain (`B05`), and exiting any in-progress
    /// recovery cleanly (`R2-05`).
    pub fn handle_event_channel_closed(&mut self, ui: &UiStore) {
        *ui.event_channel_closed.borrow_mut() = true;
        self.recovery.clear_solicited_idle_hydrate_tickets();
        ui.clear_pending_solicited_reconcile_tickets();
        fail_all_reads_on_disconnect(ui, "事件通道已关闭");
        fail_only_queued_import_and_approvals_on_channel_closed(
            ui,
            "后台事件通道已关闭，未送达请求已取消",
        );
        let mut dirty = DirtyFlags::default();
        // H08: always bump overlay & transient domains on event-channel closure so active
        // local-session scans (`imp.scanning == true`) immediately surface interruption state.
        dirty.overlay = true;
        dirty.transient = true;
        let accepted_import_seq = ui
            .transient
            .borrow_mut()
            .accepted_in_flight_import_seq
            .take();
        if let Some(batch_seq) = accepted_import_seq {
            ui.record_import_uncertain_outcome(
                batch_seq,
                "事件订阅通道已关闭，已受理导入的执行结果未知；弹窗已解锁可安全退出，请勿盲目重复导入"
                    .to_owned(),
            );
            dirty.overlay = true;
            dirty.transient = true;
        }
        if ui.fail_all_accepted_interactions_on_channel_closed(
            "事件订阅通道已关闭，已受理审批结果未知，请重连刷新状态核对后再操作",
        ) > 0
        {
            dirty.workspace = true;
            dirty.transient = true;
        }
        let isolated = self.recovery.isolated_targets();
        if let Some(msg) = self
            .recovery
            .on_recovery_failure("CoreDisconnected", "事件通道已关闭")
        {
            mark_isolated_targets_needs_reload(ui, isolated, &mut dirty);
            ui.signals.recovery_error.set(Some(msg));
            dirty.app = true;
        }
        if !dirty.is_empty() {
            ui.commit_dirty(&dirty);
        }
    }

    /// Starts a controlled `LoadInitialState` recovery resync when the user issues a fresh read
    /// while `unconfirmed_live_channel_lag` is armed after an unconfirmed recovery abort (`R2-04`).
    pub fn request_unconfirmed_read_resync(&mut self, ui: &UiStore) -> Option<RecoveryCommand> {
        if self.recovery.is_recovering() {
            return None;
        }
        let any_unconfirmed = ui.search_coordinator.borrow().unconfirmed_live_channel_lag
            || ui.page_coordinator.borrow().unconfirmed_live_channel_lag;
        if !any_unconfirmed {
            return None;
        }
        ui.search_coordinator
            .borrow_mut()
            .lagged_fence_until_initial_snapshot = true;
        {
            let mut pc = ui.page_coordinator.borrow_mut();
            pc.lagged_fence_until_initial_snapshot = true;
            pc.deferred_until_active_reload_thread = None;
        }
        let prefs_snapshot = ui.preferences.get_untracked();
        let _ = ui.arm_hydration_guard(&prefs_snapshot);
        ui.mark_remote_stream_mirror_uncertain();
        let (active_local, active_local_seq, active_remote) = active_reload_targets(ui);
        let mut metrics = ui.metrics.borrow_mut();
        Some(self.recovery.begin_resync(
            None,
            active_local,
            active_local_seq,
            active_remote,
            &mut metrics,
        ))
    }

    pub fn now_ms(&self) -> u64 {
        self.epoch_start.elapsed().as_millis() as u64
    }

    pub fn has_pending_stream(&self) -> bool {
        self.local_stream.has_pending() || self.remote_stream.has_pending()
    }

    /// Returns the shortest remaining milliseconds until a buffered local or remote delta is due.
    pub fn next_flush_delay_ms(&self, now_ms: u64) -> Option<u64> {
        match (
            self.local_stream.remaining_flush_ms(now_ms),
            self.remote_stream.remaining_flush_ms(now_ms),
        ) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (Some(a), None) => Some(a),
            (None, Some(b)) => Some(b),
            (None, None) => None,
        }
    }

    /// Processes all incoming [`SubscriberFrame`] items in strict FIFO order without time slicing
    /// (convenience entry point for deterministic batch tests).
    pub fn process_frames(
        &mut self,
        ui: &UiStore,
        frames: Vec<SubscriberFrame<SequencedEvent>>,
        now_ms: u64,
    ) -> PumpStepOutcome {
        self.process_frames_with_budget(ui, frames, now_ms, usize::MAX, Duration::from_secs(3600))
    }

    /// Processes incoming [`SubscriberFrame`] items frame-by-frame while enforcing `max_frames`
    /// and `budget` **including reduction time** (`F8`, `R2-07`). Any frames remaining once the
    /// budget is exhausted are returned untouched in `outcome.unprocessed_frames`.
    pub fn process_frames_with_budget(
        &mut self,
        ui: &UiStore,
        frames: Vec<SubscriberFrame<SequencedEvent>>,
        now_ms: u64,
        max_frames: usize,
        budget: Duration,
    ) -> PumpStepOutcome {
        let now = Instant::now();
        let stamped = frames.into_iter().map(|f| (f, now)).collect();
        self.process_stamped_frames_with_budget(ui, stamped, now_ms, max_frames, budget)
    }

    /// Processes pre-stamped `(frame, received_at)` tuples carrying exact dequeue timestamps
    /// (`R2-07`), setting `outcome.hit_budget = true` whenever either `max_frames` OR `budget` is
    /// reached so the pump loop yields even when local `overflow` is empty!
    pub fn process_stamped_frames_with_budget(
        &mut self,
        ui: &UiStore,
        frames: Vec<(SubscriberFrame<SequencedEvent>, Instant)>,
        now_ms: u64,
        max_frames: usize,
        budget: Duration,
    ) -> PumpStepOutcome {
        self.flush_pending_recovery_target(ui);
        let mut entered_recovery = self.recovery.is_recovering();
        let recovery_started_at = self.recovery.recovery_started_at();

        let mut dirty = DirtyFlags::default();
        let mut effects = Vec::new();
        let mut outcome = PumpStepOutcome::default();
        let turn_start = Instant::now();
        let mut processed = 0usize;
        let mut iter = frames.into_iter();

        while let Some((frame, frame_received_at)) = iter.next() {
            if self.stopped {
                break;
            }
            match frame {
                SubscriberFrame::Lagged { missed_from_seq } => {
                    entered_recovery = true;
                    // 1. Flush all already-received buffered deltas BEFORE entering recovery.
                    self.flush_all_streams_with_kind(
                        ui,
                        LatencyFlushKind::Boundary,
                        frame_received_at,
                        &mut dirty,
                    );
                    if let Some(rem_flush) = self.remote_stream.clear() {
                        let recv = rem_flush.first_received_at.unwrap_or(frame_received_at);
                        self.commit_remote_flushes(
                            ui,
                            vec![rem_flush],
                            recv,
                            LatencyFlushKind::Boundary,
                            &mut dirty,
                        );
                    }

                    // 2. Arm post-lag sequence baseline so the first post-ack frame does not
                    //    falsely increment `gap` (`P1-4`).
                    self.tracker.arm_post_lag_baseline();
                    {
                        let mut metrics = ui.metrics.borrow_mut();
                        metrics.lagged = metrics.lagged.saturating_add(1);
                        metrics.pending_bytes = 0;
                    }

                    // 3. Re-arm hydration guard for this recovery cycle (`R2-06`).
                    let prefs_snapshot = ui.preferences.get_untracked();
                    let _ = ui.arm_hydration_guard(&prefs_snapshot);

                    // 4. R2-04: arm the post-Lagged FIFO snapshot fence, release accepted
                    //    in-flight Search / Page slots, prune any tracked reads emitted earlier
                    //    in this batch (both `effects` and `outcome.commands`), and hold valid
                    //    queued successors until confirmed post-Lagged `InitialStateLoaded` arrives!
                    reset_in_flight_reads_on_lagged(ui, &mut effects, &mut outcome);
                    // B05 / C06: mark any Core-accepted in-flight import & interactions so ONLY
                    // confirmed post-Lagged authoritative replies reconcile them without replaying!
                    let _ = ui.mark_import_lagged_if_in_flight();
                    ui.clear_pending_solicited_reconcile_tickets();
                    let _ = ui.mark_accepted_interactions_uncertain();
                    // R2-03 / R-205h R2: an `Opened` frame may have been lost in `Lagged`, so mark
                    // the opened-stream mirror uncertain to prevent post-open `RemoteThreadStream`
                    // errors from falsely consuming a newer accepted open token.
                    ui.mark_remote_stream_mirror_uncertain();

                    // 5. Start a new generation using latest user intent (`R2-05`) and discard
                    //    any stale-generation recovery commands from earlier in this batch (`F4`).
                    let (active_local, active_local_seq, active_remote) = active_reload_targets(ui);
                    let rcmd = {
                        let mut metrics = ui.metrics.borrow_mut();
                        self.recovery.begin_resync(
                            Some(missed_from_seq),
                            active_local,
                            active_local_seq,
                            active_remote,
                            &mut metrics,
                        )
                    };
                    outcome.recovery_commands.clear();
                    outcome.post_ack_commands.clear();
                    outcome.needs_ack_resync = true;
                    outcome.post_ack_commands.push(rcmd);
                    dirty.app = true;
                }
                SubscriberFrame::Event(seq_event) => {
                    let seq = seq_event.seq;
                    let check = {
                        let mut metrics = ui.metrics.borrow_mut();
                        self.tracker.observe_incoming(seq, &mut metrics)
                    };
                    match check {
                        SeqCheck::RejectedDuplicateOrOutOfOrder => {
                            processed += 1;
                            if processed >= max_frames || turn_start.elapsed() >= budget {
                                outcome.hit_budget = true;
                                for (rem_frame, rem_ts) in iter {
                                    outcome.unprocessed_frames.push(rem_frame.clone());
                                    outcome.unprocessed_stamped_frames.push((rem_frame, rem_ts));
                                }
                                break;
                            }
                            continue;
                        }
                        SeqCheck::Accepted => {}
                        SeqCheck::AcceptedWithGap { .. } => {
                            // Forward gap without explicit Lagged: flush prefix, mark remote stream
                            // mirror uncertain regardless of current recovery state (`R-205h R3 P1`),
                            // and start recovery WITHOUT calling `ack_resync()` (`WO-200 §6.3`).
                            ui.mark_remote_stream_mirror_uncertain();
                            self.flush_all_streams_with_kind(
                                ui,
                                LatencyFlushKind::Boundary,
                                frame_received_at,
                                &mut dirty,
                            );
                            if !self.recovery.is_recovering() {
                                let prefs_snapshot = ui.preferences.get_untracked();
                                let _ = ui.arm_hydration_guard(&prefs_snapshot);
                                reset_in_flight_reads_on_lagged(ui, &mut effects, &mut outcome);
                                let _ = ui.mark_import_lagged_if_in_flight();
                                ui.clear_pending_solicited_reconcile_tickets();
                                let _ = ui.mark_accepted_interactions_uncertain();
                                let (active_local, active_local_seq, active_remote) =
                                    active_reload_targets(ui);
                                let rcmd = {
                                    let mut metrics = ui.metrics.borrow_mut();
                                    self.recovery.begin_resync(
                                        None,
                                        active_local,
                                        active_local_seq,
                                        active_remote,
                                        &mut metrics,
                                    )
                                };
                                outcome.recovery_commands.clear();
                                outcome.recovery_commands.push(rcmd);
                            }
                        }
                    }

                    // P1-4: isolate incremental deltas targeting domains awaiting authoritative
                    // post-lag snapshots so they never stack onto stale baselines.
                    if self.recovery.should_isolate_event(&seq_event.event) {
                        let mut metrics = ui.metrics.borrow_mut();
                        metrics.isolated_during_recovery =
                            metrics.isolated_during_recovery.saturating_add(1);
                        processed += 1;
                        if processed >= max_frames || turn_start.elapsed() >= budget {
                            outcome.hit_budget = true;
                            for (rem_frame, rem_ts) in iter {
                                outcome.unprocessed_frames.push(rem_frame.clone());
                                outcome.unprocessed_stamped_frames.push((rem_frame, rem_ts));
                            }
                            break;
                        }
                        continue;
                    }

                    self.apply_sequenced_event(
                        ui,
                        seq,
                        seq_event.event,
                        now_ms,
                        frame_received_at,
                        &mut dirty,
                        &mut effects,
                        &mut outcome,
                    );
                    // R2-06: immediately synchronize any target change produced by this frame
                    // (e.g. peer revocation, peer removal, thread archive) BEFORE the next frame
                    // or command pruning runs in this same batch!
                    self.consume_pending_recovery_target_in_batch(ui, &mut effects, &mut outcome);
                }
            }

            processed += 1;
            if processed >= max_frames || turn_start.elapsed() >= budget {
                outcome.hit_budget = true;
                for (rem_frame, rem_ts) in iter {
                    outcome.unprocessed_frames.push(rem_frame.clone());
                    outcome.unprocessed_stamped_frames.push((rem_frame, rem_ts));
                }
                break;
            }
        }
        outcome.processed_frames = processed;

        // R2-06: final intra-batch synchronization & pruning before publishing effects.
        self.consume_pending_recovery_target_in_batch(ui, &mut effects, &mut outcome);

        // Prune any recovery commands invalidated by a later generation in this same batch (`F4`).
        outcome
            .post_ack_commands
            .retain(|rcmd| self.recovery.is_command_valid(rcmd));
        outcome
            .recovery_commands
            .retain(|rcmd| self.recovery.is_command_valid(rcmd));

        // Update pending buffered byte metric before batch publication.
        {
            let mut metrics = ui.metrics.borrow_mut();
            metrics.pending_bytes =
                self.local_stream.pending_bytes() + self.remote_stream.pending_bytes();
        }

        // Release all model borrows and publish accumulated dirty domains in ONE reactive `batch`.
        ui.commit_dirty(&dirty);

        // Execute ordered post-publish effects.
        for eff in effects {
            match eff {
                EffectRequest::RebindRemoteStreamScope { host_id, thread_id } => {
                    if let Some(prev) = self.remote_stream.ensure_scope(&host_id, &thread_id) {
                        let mut late_dirty = DirtyFlags::default();
                        let recv = prev.first_received_at.unwrap_or(turn_start);
                        self.commit_remote_flushes(
                            ui,
                            vec![prev],
                            recv,
                            LatencyFlushKind::Boundary,
                            &mut late_dirty,
                        );
                        ui.commit_dirty(&late_dirty);
                    }
                }
                EffectRequest::ClearRemoteStreamScope => {
                    if let Some(prev) = self.remote_stream.clear() {
                        let mut late_dirty = DirtyFlags::default();
                        let recv = prev.first_received_at.unwrap_or(turn_start);
                        self.commit_remote_flushes(
                            ui,
                            vec![prev],
                            recv,
                            LatencyFlushKind::Boundary,
                            &mut late_dirty,
                        );
                        ui.commit_dirty(&late_dirty);
                    }
                }
                EffectRequest::StopPump => {
                    self.stopped = true;
                }
                EffectRequest::DispatchCommand(cmd) => {
                    // G01 + P1-1: re-verify live remote pending slot before pushing ordinary
                    // `LoadRemoteTranscriptPage` successors to `outcome.commands` as well!
                    let allow = match &*cmd {
                        UiCommand::LoadRemoteTranscriptPage {
                            host_id,
                            thread_id,
                            before_seq,
                            after_seq,
                            ..
                        } => {
                            let (dir, cursor) = super::dispatch::remote_page_direction_and_cursor(
                                *before_seq,
                                *after_seq,
                            );
                            ui.page_coordinator
                                .borrow()
                                .has_remote_pending_slot(host_id, thread_id, dir, cursor)
                        }
                        _ => true,
                    };
                    if allow {
                        outcome.push_command(*cmd);
                    }
                }
                EffectRequest::DispatchRemoteDisambiguationConfirm {
                    host_id,
                    thread_id,
                    direction,
                    generation,
                    command,
                } => {
                    // G01: re-verify that the disambiguating pending slot was NOT already settled
                    // or drained by a later frame in this same batch before pushing to `outcome`.
                    let still_pending = ui
                        .page_coordinator
                        .borrow()
                        .has_remote_disambiguating_pending(
                            &host_id, &thread_id, direction, generation,
                        );
                    if still_pending {
                        outcome.push_command(*command);
                    }
                }
                EffectRequest::DispatchTrackedRead {
                    command,
                    read_track,
                } => {
                    outcome.push_tracked_read(*command, read_track);
                }
                EffectRequest::SolicitInteractionReconcile {
                    ticket,
                    local_thread_ids,
                    remote_targets,
                } => {
                    outcome
                        .solicited_reconciles
                        .push((ticket, local_thread_ids, remote_targets));
                }
                other => {
                    apply_ui_effect_immediate(ui, other);
                }
            }
        }

        // R2-06: re-sync and deduplicate once more after executing effects in case an effect
        // emitted a target update or queued a load covered by recovery.
        let mut empty_effects = Vec::new();
        self.consume_pending_recovery_target_in_batch(ui, &mut empty_effects, &mut outcome);

        // R2-03 / P2-09 / R2-P2-04: if a Lagged recovery cycle just completed back to Idle,
        // transition any unresolved `PendingThreadCreate` accepted at or before
        // `recovery_started_at` into `ExpiredAwaitingVerification` (leaving creations submitted
        // *during* recovery untouched!).
        let now_after = Instant::now();
        if entered_recovery
            && !self.recovery.is_recovering()
            && let Some(started_at) = self
                .recovery
                .last_finished_recovery_started_at()
                .or(recovery_started_at)
        {
            let _ = mark_pending_thread_create_uncertain_on_recovery(ui, started_at, now_after);
        }
        let _ = check_pending_thread_create_timeout(ui, now_after);

        outcome
    }

    #[allow(clippy::too_many_arguments)]
    fn apply_sequenced_event(
        &mut self,
        ui: &UiStore,
        seq: u64,
        event: CoreEvent,
        now_ms: u64,
        received_at: Instant,
        dirty: &mut DirtyFlags,
        effects: &mut Vec<EffectRequest>,
        outcome: &mut PumpStepOutcome,
    ) {
        match event {
            CoreEvent::StreamTextDelta {
                thread_id,
                item_id,
                delta,
            } => {
                if delta.is_empty() {
                    let mut metrics = ui.metrics.borrow_mut();
                    self.tracker.mark_applied(seq, &mut metrics);
                    return;
                }
                self.flush_remote_stream_with_kind(
                    ui,
                    LatencyFlushKind::Boundary,
                    received_at,
                    dirty,
                );
                let flushes = self.local_stream.push_delta_at(
                    seq,
                    &thread_id,
                    &item_id,
                    StreamDeltaKind::AssistantText,
                    &delta,
                    now_ms,
                    received_at,
                );
                self.commit_local_flushes(
                    ui,
                    flushes,
                    received_at,
                    LatencyFlushKind::Coalesced,
                    dirty,
                );
            }
            CoreEvent::ReasoningDelta {
                thread_id,
                item_id,
                delta,
                is_summary,
            } => {
                if delta.is_empty() {
                    let mut metrics = ui.metrics.borrow_mut();
                    self.tracker.mark_applied(seq, &mut metrics);
                    return;
                }
                self.flush_remote_stream_with_kind(
                    ui,
                    LatencyFlushKind::Boundary,
                    received_at,
                    dirty,
                );
                let kind = if is_summary {
                    StreamDeltaKind::ReasoningSummary
                } else {
                    StreamDeltaKind::ReasoningDetail
                };
                let flushes = self.local_stream.push_delta_at(
                    seq,
                    &thread_id,
                    &item_id,
                    kind,
                    &delta,
                    now_ms,
                    received_at,
                );
                self.commit_local_flushes(
                    ui,
                    flushes,
                    received_at,
                    LatencyFlushKind::Coalesced,
                    dirty,
                );
            }
            CoreEvent::ToolOutputDelta {
                thread_id,
                item_id,
                delta,
            } => {
                if delta.is_empty() {
                    let mut metrics = ui.metrics.borrow_mut();
                    self.tracker.mark_applied(seq, &mut metrics);
                    return;
                }
                self.flush_remote_stream_with_kind(
                    ui,
                    LatencyFlushKind::Boundary,
                    received_at,
                    dirty,
                );
                let flushes = self.local_stream.push_delta_at(
                    seq,
                    &thread_id,
                    &item_id,
                    StreamDeltaKind::ToolOutput,
                    &delta,
                    now_ms,
                    received_at,
                );
                self.commit_local_flushes(
                    ui,
                    flushes,
                    received_at,
                    LatencyFlushKind::Coalesced,
                    dirty,
                );
            }
            CoreEvent::RemoteThreadUpdated {
                host_id,
                thread_id,
                update: RemoteThreadViewUpdate::StreamTextDelta { item_id, delta },
                ..
            } => {
                if delta.is_empty() {
                    let mut metrics = ui.metrics.borrow_mut();
                    self.tracker.mark_applied(seq, &mut metrics);
                    return;
                }
                self.flush_local_stream_with_kind(
                    ui,
                    LatencyFlushKind::Boundary,
                    received_at,
                    dirty,
                );
                let flushes = self.remote_stream.push_delta_at(
                    seq,
                    &host_id,
                    &thread_id,
                    &item_id,
                    StreamDeltaKind::AssistantText,
                    &delta,
                    now_ms,
                    received_at,
                );
                self.commit_remote_flushes(
                    ui,
                    flushes,
                    received_at,
                    LatencyFlushKind::Coalesced,
                    dirty,
                );
            }
            CoreEvent::RemoteThreadUpdated {
                host_id,
                thread_id,
                update:
                    RemoteThreadViewUpdate::ReasoningDelta {
                        item_id,
                        delta,
                        is_summary,
                    },
                ..
            } => {
                if delta.is_empty() {
                    let mut metrics = ui.metrics.borrow_mut();
                    self.tracker.mark_applied(seq, &mut metrics);
                    return;
                }
                self.flush_local_stream_with_kind(
                    ui,
                    LatencyFlushKind::Boundary,
                    received_at,
                    dirty,
                );
                let kind = if is_summary {
                    StreamDeltaKind::ReasoningSummary
                } else {
                    StreamDeltaKind::ReasoningDetail
                };
                let flushes = self.remote_stream.push_delta_at(
                    seq,
                    &host_id,
                    &thread_id,
                    &item_id,
                    kind,
                    &delta,
                    now_ms,
                    received_at,
                );
                self.commit_remote_flushes(
                    ui,
                    flushes,
                    received_at,
                    LatencyFlushKind::Coalesced,
                    dirty,
                );
            }
            CoreEvent::RemoteThreadUpdated {
                host_id,
                thread_id,
                update: RemoteThreadViewUpdate::ToolOutputDelta { item_id, delta },
                ..
            } => {
                if delta.is_empty() {
                    let mut metrics = ui.metrics.borrow_mut();
                    self.tracker.mark_applied(seq, &mut metrics);
                    return;
                }
                self.flush_local_stream_with_kind(
                    ui,
                    LatencyFlushKind::Boundary,
                    received_at,
                    dirty,
                );
                let flushes = self.remote_stream.push_delta_at(
                    seq,
                    &host_id,
                    &thread_id,
                    &item_id,
                    StreamDeltaKind::ToolOutput,
                    &delta,
                    now_ms,
                    received_at,
                );
                self.commit_remote_flushes(
                    ui,
                    flushes,
                    received_at,
                    LatencyFlushKind::Coalesced,
                    dirty,
                );
            }
            other => {
                // Any non-delta event flushes all buffered text BEFORE applying (`WO-200 §6.2`).
                self.flush_all_streams_with_kind(
                    ui,
                    LatencyFlushKind::Boundary,
                    received_at,
                    dirty,
                );

                // R2-05: classify snapshot / open ownership in RecoveryCoordinator STRICTLY BEFORE
                // calling `reduce()` or binding remote stream so stale-generation, backpressure-
                // unaccepted, or unsolicited Idle snapshots NEVER mutate `WorkbenchStore`!
                // When an ambiguous reply arrives after a prior accepted generation, drop it
                // before `reduce()` AND emit one bounded confirmation re-fetch so recovery still
                // succeeds if the old reply was genuinely lost in a second `Lagged` overflow!
                let prefs_for_classify = ui.preferences.get_untracked();
                // G03: during `AwaitingPinnedHydration`, treat a current-stage recovery command
                // still sitting unsent in this same batch's `outcome.recovery_commands` /
                // `outcome.post_ack_commands` identically to a backpressured unaccepted command so
                // an earlier/delegated frame in the same batch can NEVER consume or skip a
                // not-yet-dispatched recovery hydration read!
                let current_stage_pending_in_batch = matches!(
                    self.recovery.stage,
                    RecoveryStage::AwaitingPinnedHydration { .. }
                ) && outcome
                    .recovery_commands
                    .iter()
                    .chain(outcome.post_ack_commands.iter())
                    .any(|rcmd| self.recovery.is_command_valid(rcmd));
                let current_stage_queued_in_backpressure = current_stage_pending_in_batch
                    || ui.pending_backpressure.borrow().iter().any(|entry| {
                        entry
                            .recovery
                            .as_ref()
                            .is_some_and(|meta| self.recovery.is_meta_valid(meta))
                    });
                match self.recovery.classify_incoming_event_with_context(
                    &other,
                    &prefs_for_classify,
                    current_stage_queued_in_backpressure,
                ) {
                    RecoveryEventDisposition::DropStale => {
                        if let CoreEvent::RemoteThreadOpened {
                            host_id, thread, ..
                        } = &other
                        {
                            ui.record_uncertain_opened_stream(
                                host_id.clone(),
                                thread.thread_id.clone(),
                            );
                        }
                        let mut metrics = ui.metrics.borrow_mut();
                        self.tracker.mark_applied(seq, &mut metrics);
                        return;
                    }
                    RecoveryEventDisposition::DropAmbiguousAndRefetch(confirm_cmd) => {
                        if let CoreEvent::RemoteThreadOpened {
                            host_id, thread, ..
                        } = &other
                        {
                            ui.record_uncertain_opened_stream(
                                host_id.clone(),
                                thread.thread_id.clone(),
                            );
                        }
                        outcome.recovery_commands.push(confirm_cmd);
                        let mut metrics = ui.metrics.borrow_mut();
                        self.tracker.mark_applied(seq, &mut metrics);
                        return;
                    }
                    RecoveryEventDisposition::Accept => {}
                }

                let recovery_advance = match &other {
                    CoreEvent::InitialStateLoaded(_) => Some(InBandRecoveryAdvance::InitialState),
                    CoreEvent::PinnedThreadsHydrated { .. } => {
                        Some(InBandRecoveryAdvance::PinnedHydrated)
                    }
                    CoreEvent::ThreadSelected { thread, .. } => {
                        Some(InBandRecoveryAdvance::ActiveThread {
                            local_id: Some(thread.id.clone()),
                            remote: None,
                        })
                    }
                    CoreEvent::RemoteThreadOpened {
                        host_id, thread, ..
                    } => Some(InBandRecoveryAdvance::ActiveThread {
                        local_id: None,
                        remote: Some((host_id.clone(), thread.thread_id.clone())),
                    }),
                    CoreEvent::Error { operation, message } => {
                        Some(InBandRecoveryAdvance::Failure {
                            operation: operation.clone(),
                            message: message.clone(),
                        })
                    }
                    _ => None,
                };
                if matches!(&other, CoreEvent::PinnedThreadsHydrated { .. }) {
                    // E04 + G03 + I02 + M02 + M03 + M04: hand the exact classifier-matched
                    // `(ticket, covered_thread_ids)`, confirmed-absent/followup metadata, and
                    // `classified_by_pump = true` to `reduce()` so reducer NEVER falls back to
                    // `UiStore`'s bare permit matcher and both layers stay 100% synchronized.
                    let matched_permit = self.recovery.take_last_matched_hydrate_permit();
                    let confirmed_absent_ids =
                        self.recovery.take_last_hydrate_confirmed_absent_ids();
                    let followup_ids = self.recovery.take_last_hydrate_followup_ids();
                    let is_partial_recovery = self.recovery.is_last_recovery_hydrate_partial();
                    let is_unconfirmed_exit =
                        self.recovery.is_last_recovery_hydrate_unconfirmed_exit();
                    let recovery_absent_ids = self.recovery.take_last_recovery_hydrate_absent_ids();
                    let mut tr = ui.transient.borrow_mut();
                    tr.current_frame_matched_hydrate_permit = matched_permit;
                    tr.current_frame_hydrate_classified_by_pump = true;
                    tr.current_frame_hydrate_confirmed_absent_ids = confirmed_absent_ids;
                    tr.current_frame_hydrate_followup_ids = followup_ids;
                    tr.current_frame_partial_recovery_hydrate = is_partial_recovery;
                    tr.current_frame_recovery_unconfirmed_exit = is_unconfirmed_exit;
                    tr.current_frame_recovery_absent_ids = recovery_absent_ids;
                }
                let mut pump_classified_hydrate_error: Option<Option<u64>> = None;
                if let CoreEvent::Error { operation, .. } = &other
                    && super::recovery::parse_operation_and_target(operation).0
                        == "HydratePinnedThreads"
                {
                    // N11: classify and pop strictly ONE FIFO-front hydrate batch BEFORE `reduce()`
                    // so `reducer` and `InBandRecoveryAdvance::Failure` share one exact owner.
                    let popped_solicited = self.recovery.classify_and_pop_front_hydrate_error();
                    pump_classified_hydrate_error = Some(popped_solicited);
                    ui.transient
                        .borrow_mut()
                        .current_frame_hydrate_error_classified_by_pump = Some(popped_solicited);
                }
                let effects_before = effects.len();
                reduce(ui, other, dirty, effects);

                // R2-03 / R2-05: bind `remote_stream` immediately in the same batch ONLY when
                // `reduce()` actually accepted `RemoteThreadOpened` (emitted `RebindRemoteStreamScope`),
                // NEVER for a stale/rejected open!
                let accepted_remote_scope = effects[effects_before..].iter().find_map(|eff| {
                    if let EffectRequest::RebindRemoteStreamScope { host_id, thread_id } = eff {
                        Some((host_id.clone(), thread_id.clone()))
                    } else {
                        None
                    }
                });
                if let Some((host_id, thread_id)) = accepted_remote_scope
                    && let Some(prev) = self.remote_stream.bind_scope(host_id, thread_id)
                {
                    let recv = prev.first_received_at.unwrap_or(received_at);
                    self.commit_remote_flushes(
                        ui,
                        vec![prev],
                        recv,
                        LatencyFlushKind::Boundary,
                        dirty,
                    );
                }

                if let Some(advance) = recovery_advance {
                    let frame_gen = self.recovery.current_generation();
                    match advance {
                        InBandRecoveryAdvance::InitialState => {
                            // R2-06: consume any target convergence emitted by `reduce(InitialStateLoaded)`
                            // (e.g., removing/revoking a paired peer whose removal frame was dropped by
                            // `Lagged`) BEFORE `on_initial_state_loaded` builds the next recovery command!
                            self.flush_pending_recovery_target(ui);
                            let was_awaiting_initial = matches!(
                                self.recovery.stage,
                                RecoveryStage::AwaitingInitialState { .. }
                            );
                            let had_isolated_reads =
                                ui.search_coordinator.borrow().is_read_isolated()
                                    || ui.page_coordinator.borrow().is_read_isolated();
                            let prefs_snapshot = ui.preferences.get_untracked();
                            let missing_uncertain_locals =
                                ui.unconfirmed_local_uncertain_thread_ids_missing_from_model();
                            if let Some(mut rcmd) = self
                                .recovery
                                .on_initial_state_loaded(frame_gen, &prefs_snapshot)
                            {
                                if let UiCommand::HydratePinnedThreads { ref mut thread_ids } =
                                    rcmd.command
                                {
                                    let mut all_ids = super::ingress::collect_local_hydration_ids(
                                        &prefs_snapshot,
                                    );
                                    for tid in &missing_uncertain_locals {
                                        if !all_ids.iter().any(|existing| existing == tid) {
                                            all_ids.push(tid.clone());
                                        }
                                    }
                                    let page0_covered = ui
                                        .transient
                                        .borrow()
                                        .last_initial_state_page0_local_ids
                                        .clone();
                                    *thread_ids =
                                        self.recovery.prepare_initial_recovery_hydrate_batch(
                                            &all_ids,
                                            &page0_covered,
                                        );
                                    let _ = ui.arm_hydration_guard(&prefs_snapshot);
                                } else if !missing_uncertain_locals.is_empty() {
                                    let reload_local = self
                                        .recovery
                                        .pending_local_reload_thread()
                                        .map(str::to_owned);
                                    let uncovered: Vec<String> = missing_uncertain_locals
                                        .into_iter()
                                        .filter(|tid| reload_local.as_deref() != Some(tid.as_str()))
                                        .collect();
                                    if !uncovered.is_empty() {
                                        let ticket = ui.next_reconcile_ticket();
                                        outcome.solicited_reconciles.push((
                                            ticket,
                                            uncovered,
                                            Vec::new(),
                                        ));
                                    }
                                }
                                outcome.recovery_commands.push(rcmd);
                            } else if !missing_uncertain_locals.is_empty() {
                                let ticket = ui.next_reconcile_ticket();
                                outcome.solicited_reconciles.push((
                                    ticket,
                                    missing_uncertain_locals,
                                    Vec::new(),
                                ));
                            }
                            // R2-04: confirmed post-Lagged `InitialStateLoaded` proves all
                            // pre-Lagged synchronous local reads have drained on Core's FIFO
                            // queue. Lift the Search fence immediately and lift the Page old-reply
                            // fence while deferring `PageConsumer::Transcript` pagination for any
                            // local active thread still awaiting `PinnedThreadsHydrated` /
                            // `ThreadSelected(T)` reload!
                            if was_awaiting_initial || had_isolated_reads {
                                release_lagged_read_fence_and_promote(ui, &self.recovery, outcome);
                            }
                            ui.signals.recovery_error.set(None);
                        }
                        InBandRecoveryAdvance::PinnedHydrated => {
                            let _ = self.recovery.take_last_accepted_hydrate_reconcile_ticket();
                            if let Some(rcmd) = self.recovery.on_pinned_threads_hydrated(frame_gen)
                            {
                                outcome.recovery_commands.push(rcmd);
                            }
                            sync_deferred_page_reload_and_promote(ui, &self.recovery, outcome);
                        }
                        InBandRecoveryAdvance::ActiveThread { local_id, remote } => {
                            let remote_ref = remote.as_ref().map(|(h, t)| (h.as_str(), t.as_str()));
                            if self.recovery.on_active_thread_reloaded(
                                frame_gen,
                                local_id.as_deref(),
                                remote_ref,
                            ) {
                                // E01 + C06: extract `lag_ticket` BEFORE calling reconcile so the
                                // temporary `RefMut<TransientPayloads>` is dropped first (zero
                                // dynamic `RefCell` double-borrow panic!).
                                let lag_ticket = ui
                                    .transient
                                    .borrow_mut()
                                    .pending_lag_active_reload_ticket
                                    .take();
                                if let Some(lag_ticket) = lag_ticket {
                                    let changed = if let Some((h, t)) = remote_ref {
                                        let sw = ui
                                            .model
                                            .borrow()
                                            .active_remote_thread
                                            .as_ref()
                                            .filter(|v| v.host_id == h && v.summary.thread_id == t)
                                            .and_then(|v| {
                                                (!v.shared_workspace_id.is_empty())
                                                    .then(|| v.shared_workspace_id.clone())
                                            });
                                        ui.reconcile_remote_thread_interactions(
                                            h,
                                            sw.as_deref(),
                                            t,
                                            Some(lag_ticket),
                                        )
                                    } else if let Some(tid) = local_id.as_deref() {
                                        ui.reconcile_local_threads_interactions(
                                            &[tid.to_owned()],
                                            Some(lag_ticket),
                                        )
                                    } else {
                                        0
                                    };
                                    if changed > 0 {
                                        dirty.workspace = true;
                                        dirty.transient = true;
                                        if let Some((h, t)) = remote_ref
                                            && !ui.has_accepted_remote_interaction_in_flight(h, t)
                                        {
                                            effects.push(
                                                EffectRequest::PumpSerializedRemoteInteraction {
                                                    host_id: h.to_owned(),
                                                    thread_id: t.to_owned(),
                                                },
                                            );
                                        }
                                    }
                                }
                                ui.signals.recovery_error.set(None);
                            }
                            sync_deferred_page_reload_and_promote(ui, &self.recovery, outcome);
                        }
                        InBandRecoveryAdvance::Failure { operation, message } => {
                            let handled_solicited_err =
                                matches!(pump_classified_hydrate_error, Some(Some(_)));
                            if !handled_solicited_err {
                                let isolated = self.recovery.isolated_targets();
                                if let Some(err) =
                                    self.recovery.on_recovery_failure(&operation, &message)
                                {
                                    fail_fenced_reads_on_recovery_abort(ui, &operation, &err);
                                    mark_isolated_targets_needs_reload(ui, isolated, dirty);
                                    ui.signals.recovery_error.set(Some(err));
                                    dirty.app = true;
                                }
                            }
                        }
                    }
                }
                let mut metrics = ui.metrics.borrow_mut();
                self.tracker.mark_applied(seq, &mut metrics);
            }
        }
    }

    fn commit_local_flushes(
        &mut self,
        ui: &UiStore,
        flushes: Vec<super::stream::LocalStreamFlush>,
        fallback_received_at: Instant,
        flush_kind: LatencyFlushKind,
        dirty: &mut DirtyFlags,
    ) {
        for flush in flushes {
            match apply_local_stream_flush(ui, &flush, dirty) {
                StreamFlushOutcome::Applied => {
                    let reduced_at = Instant::now();
                    let received_at = flush.first_received_at.unwrap_or(fallback_received_at);
                    {
                        let mut metrics = ui.metrics.borrow_mut();
                        metrics.committed_chunks = metrics.committed_chunks.saturating_add(1);
                        self.tracker.mark_applied(flush.max_seq, &mut metrics);
                    }
                    record_render_latency(RenderLatencySample {
                        min_seq: flush.min_seq,
                        seq: flush.max_seq,
                        received_at,
                        enqueued_at: lookup_replay_enqueued_at(flush.min_seq),
                        reduced_at,
                        presented_at: None,
                        present_state: LatencyPresentState::Unshown,
                        window_id: "workbench",
                        content: LatencyContentKey {
                            host_id: None,
                            thread_id: flush.thread_id,
                            item_id: Some(flush.item_id),
                        },
                        merged_chunks: flush.merged_chunks,
                        flush_kind,
                    });
                }
                StreamFlushOutcome::NeedsPageReload { .. } => {
                    // P1-3: non-resident thread was NOT applied; do NOT advance applied watermark.
                }
            }
        }
    }

    fn commit_remote_flushes(
        &mut self,
        ui: &UiStore,
        flushes: Vec<super::stream::RemoteStreamFlush>,
        fallback_received_at: Instant,
        flush_kind: LatencyFlushKind,
        dirty: &mut DirtyFlags,
    ) {
        for flush in flushes {
            match apply_remote_stream_flush(ui, &flush, dirty) {
                StreamFlushOutcome::Applied => {
                    let reduced_at = Instant::now();
                    let received_at = flush.first_received_at.unwrap_or(fallback_received_at);
                    {
                        let mut metrics = ui.metrics.borrow_mut();
                        metrics.committed_chunks = metrics.committed_chunks.saturating_add(1);
                        self.tracker.mark_applied(flush.max_seq, &mut metrics);
                    }
                    record_render_latency(RenderLatencySample {
                        min_seq: flush.min_seq,
                        seq: flush.max_seq,
                        received_at,
                        enqueued_at: lookup_replay_enqueued_at(flush.min_seq),
                        reduced_at,
                        presented_at: None,
                        present_state: LatencyPresentState::Unshown,
                        window_id: "workbench",
                        content: LatencyContentKey {
                            host_id: Some(flush.host_id),
                            thread_id: flush.thread_id,
                            item_id: Some(flush.item_id),
                        },
                        merged_chunks: flush.merged_chunks,
                        flush_kind,
                    });
                }
                StreamFlushOutcome::NeedsPageReload { .. } => {
                    // P1-3: non-resident remote view was NOT applied; do NOT advance applied watermark.
                }
            }
        }
    }

    fn flush_local_stream_with_kind(
        &mut self,
        ui: &UiStore,
        flush_kind: LatencyFlushKind,
        fallback_received_at: Instant,
        dirty: &mut DirtyFlags,
    ) {
        if let Some(flush) = self.local_stream.flush_now() {
            let received_at = flush.first_received_at.unwrap_or(fallback_received_at);
            self.commit_local_flushes(ui, vec![flush], received_at, flush_kind, dirty);
        }
    }

    fn flush_remote_stream_with_kind(
        &mut self,
        ui: &UiStore,
        flush_kind: LatencyFlushKind,
        fallback_received_at: Instant,
        dirty: &mut DirtyFlags,
    ) {
        if let Some(flush) = self.remote_stream.flush_now() {
            let received_at = flush.first_received_at.unwrap_or(fallback_received_at);
            self.commit_remote_flushes(ui, vec![flush], received_at, flush_kind, dirty);
        }
    }

    fn flush_all_streams_with_kind(
        &mut self,
        ui: &UiStore,
        flush_kind: LatencyFlushKind,
        fallback_received_at: Instant,
        dirty: &mut DirtyFlags,
    ) {
        self.flush_local_stream_with_kind(ui, flush_kind, fallback_received_at, dirty);
        self.flush_remote_stream_with_kind(ui, flush_kind, fallback_received_at, dirty);
    }

    /// Forces immediate flush of both local and remote stream buffers into `UiStore` with boundary
    /// latency telemetry (`F8`).
    pub fn flush_all_streams(&mut self, ui: &UiStore, dirty: &mut DirtyFlags) {
        self.flush_all_streams_with_kind(ui, LatencyFlushKind::Boundary, Instant::now(), dirty);
    }

    /// Polls time-bounded 16 ms flush for tail deltas and records `TailTimer` latency samples (`F8`).
    pub fn poll_tail_flush(&mut self, ui: &UiStore, now_ms: u64) -> bool {
        let mut dirty = DirtyFlags::default();
        let mut flushed = false;
        let now = Instant::now();
        if let Some(local) = self.local_stream.poll_flush(now_ms) {
            let received_at = local.first_received_at.unwrap_or(now);
            let before_chunks = ui.metrics.borrow().committed_chunks;
            self.commit_local_flushes(
                ui,
                vec![local],
                received_at,
                LatencyFlushKind::TailTimer,
                &mut dirty,
            );
            flushed |= ui.metrics.borrow().committed_chunks > before_chunks || !dirty.is_empty();
        }
        if let Some(remote) = self.remote_stream.poll_flush(now_ms) {
            let received_at = remote.first_received_at.unwrap_or(now);
            let before_chunks = ui.metrics.borrow().committed_chunks;
            self.commit_remote_flushes(
                ui,
                vec![remote],
                received_at,
                LatencyFlushKind::TailTimer,
                &mut dirty,
            );
            flushed |= ui.metrics.borrow().committed_chunks > before_chunks || !dirty.is_empty();
        }
        {
            let mut metrics = ui.metrics.borrow_mut();
            metrics.pending_bytes =
                self.local_stream.pending_bytes() + self.remote_stream.pending_bytes();
        }
        if flushed {
            ui.commit_dirty(&dirty);
        }
        flushed
    }
}

enum InBandRecoveryAdvance {
    InitialState,
    PinnedHydrated,
    ActiveThread {
        local_id: Option<String>,
        remote: Option<(String, String)>,
    },
    Failure {
        operation: String,
        message: String,
    },
}

fn mark_isolated_targets_needs_reload(
    ui: &UiStore,
    isolated: (Option<String>, Option<(String, String)>),
    dirty: &mut DirtyFlags,
) {
    if let Some(local_tid) = isolated.0
        && ui.mark_thread_needs_page_reload(Origin::Local, local_tid)
    {
        dirty.needs_page_reload = true;
    }
    if let Some((host, tid)) = isolated.1
        && ui.mark_thread_needs_page_reload(Origin::Remote { host }, tid)
    {
        dirty.needs_page_reload = true;
    }
}

/// Resolves the authoritative reload target prioritizing the user's latest intent (`latest_selection`,
/// including `NewThread` empty state, local `target_local_seq`, and remote targets) ahead of any
/// older loaded model (`R2-04`, `R2-05`).
fn active_reload_targets(
    ui: &UiStore,
) -> (
    Option<String>,
    Option<i64>,
    Option<(String, String, Option<String>)>,
) {
    if let Some(sel) = ui.latest_selection.borrow().clone() {
        return match sel {
            LatestSelectionTarget::NewThread { .. } => (None, None, None),
            LatestSelectionTarget::Thread {
                host_id: Some(host_id),
                shared_workspace_id,
                thread_id,
                ..
            } => (None, None, Some((host_id, thread_id, shared_workspace_id))),
            LatestSelectionTarget::Thread {
                host_id: None,
                thread_id,
                target_local_seq,
                ..
            } => (Some(thread_id), target_local_seq, None),
        };
    }
    let model = ui.model.borrow();
    let remote = model.active_remote_thread.as_ref().map(|r| {
        (
            r.host_id.clone(),
            r.summary.thread_id.clone(),
            (!r.shared_workspace_id.is_empty()).then(|| r.shared_workspace_id.clone()),
        )
    });
    (model.active_thread_id.clone(), None, remote)
}

/// Arms the post-`Lagged` / post-gap FIFO snapshot fence on Search & Page coordinators, releases
/// accepted in-flight slots whose replies may have been lost or delayed, keeps valid queued
/// successors (updating same-consumer generations per `P1-01`), prunes any tracked reads already
/// queued in `outcome.commands` earlier in the same batch, and holds dispatching until confirmed
/// post-`Lagged` `InitialStateLoaded` arrives (`R2-04`).
fn reset_in_flight_reads_on_lagged(
    ui: &UiStore,
    effects: &mut Vec<EffectRequest>,
    outcome: &mut PumpStepOutcome,
) {
    let mut cancelled_reads: Vec<ReadTrackMeta> = Vec::new();
    {
        let mut coord = ui.search_coordinator.borrow_mut();
        coord.lagged_fence_until_initial_snapshot = true;
        if let Some(lost) = coord.in_flight.take() {
            let prev_gen = coord.current_generation(lost.consumer);
            let next_gen = coord.bump_generation(lost.consumer);
            // P1-01: keep a valid queued successor for the SAME consumer alive across the
            // Lagged generation bump while still rejecting late replies from `lost`.
            let same_consumer_queued = match lost.consumer {
                crate::contracts::SearchConsumer::Sidebar => &mut coord.queued_sidebar,
                crate::contracts::SearchConsumer::Palette => &mut coord.queued_palette,
            };
            if let Some(ref mut queued) = *same_consumer_queued
                && queued.generation == prev_gen
            {
                queued.generation = next_gen;
            }
            coord.last_error =
                Some("事件通道 Lagged 溢出，已暂停读后继直至恢复快照确认".to_owned());
            coord.fence_notice_active = true;
        }
        if let Some(pending) = coord.pending_dispatch.take() {
            cancelled_reads.push(ReadTrackMeta::Search {
                consumer: pending.consumer,
                generation: pending.generation,
            });
            let current_gen = coord.current_generation(pending.consumer);
            let slot = match pending.consumer {
                crate::contracts::SearchConsumer::Sidebar => &mut coord.queued_sidebar,
                crate::contracts::SearchConsumer::Palette => &mut coord.queued_palette,
            };
            if slot.is_none() && pending.generation == current_gen {
                *slot = Some(pending);
            }
        }
        *ui.active_search.borrow_mut() = None;
    }

    let mut lost_pages: Vec<(crate::store::ActivePageRequest, Option<String>)> = Vec::new();
    {
        let mut coord = ui.page_coordinator.borrow_mut();
        let coord = &mut *coord;

        coord.lagged_fence_until_initial_snapshot = true;
        coord.deferred_until_active_reload_thread = None;
        // F15 + C02: invalidate ONLY the exact lost in-flight generation in
        // `invalidated_generations` WITHOUT advancing `min_valid_gen` or mutating queued
        // successors' birth generations, so an in-place replaced newer generation (`B4`) lost on
        // `Lagged` never silently skips an earlier-numbered queued successor (`C3`)!
        if let Some(lost) = coord.older_in_flight.take() {
            coord.remove_request_tracking(lost.consumer, PageDirection::Older, lost.generation);
            coord.record_invalidated_generation(
                lost.consumer,
                PageDirection::Older,
                lost.generation,
            );
            coord.last_error =
                Some("事件通道 Lagged 溢出，已暂停读后继直至恢复快照确认".to_owned());
            coord.fence_notice_active = true;
            lost_pages.push((lost, None));
        }
        if let Some(lost) = coord.newer_in_flight.take() {
            coord.remove_request_tracking(lost.consumer, PageDirection::Newer, lost.generation);
            coord.record_invalidated_generation(
                lost.consumer,
                PageDirection::Newer,
                lost.generation,
            );
            coord.last_error =
                Some("事件通道 Lagged 溢出，已暂停读后继直至恢复快照确认".to_owned());
            coord.fence_notice_active = true;
            lost_pages.push((lost, None));
        }
        // C01 + E02 + P1-1: record abandoned in-flight remote page budget for Core-accepted tasks
        // (including disambiguating-pending requests whose original task was Core-accepted), clear
        // disambiguation/twin state, and drain pending/queued remote pages.
        if !coord.remote_in_flight_pages.is_empty()
            || !coord.remote_pending_dispatch_pages.is_empty()
            || !coord.remote_queued_pages.is_empty()
        {
            for (req, sw) in std::mem::take(&mut coord.remote_in_flight_pages) {
                coord.clear_remote_disambiguation_for_req(&req);
                if let Some(ref h) = req.host_id {
                    coord.note_abandoned_remote_in_flight(h.clone(), req.thread_id.clone());
                }
                lost_pages.push((req, sw));
            }
            for (req, sw) in std::mem::take(&mut coord.remote_pending_dispatch_pages) {
                let was_disambig = coord.is_remote_disambiguating_pending(&req);
                coord.clear_remote_disambiguation_for_req(&req);
                if was_disambig && let Some(ref h) = req.host_id {
                    coord.note_abandoned_remote_in_flight(h.clone(), req.thread_id.clone());
                }
                lost_pages.push((req, sw));
            }
            lost_pages.extend(coord.remote_queued_pages.drain(..));
            coord.remote_duplicate_twin_counts.clear();
            coord.isolated_remote_history_seqs.clear();
            coord.clear_all_remote_slot_prefilled_seqs();
            coord.last_error =
                Some("事件通道 Lagged 溢出，已暂停读后继直至恢复快照确认".to_owned());
            coord.fence_notice_active = true;
        }
        if let Some(pending) = coord.older_pending_dispatch.take() {
            cancelled_reads.push(ReadTrackMeta::Page {
                consumer: pending.consumer,
                direction: PageDirection::Older,
                generation: pending.generation,
            });
            // C02: preserve original `pending.generation` verbatim when re-queueing!
            if coord.is_generation_valid(pending.consumer, PageDirection::Older, pending.generation)
            {
                if let Some(replaced) = coord.push_queued_request(pending) {
                    coord.remove_request_tracking(
                        replaced.consumer,
                        PageDirection::Older,
                        replaced.generation,
                    );
                    lost_pages.push((replaced, None));
                }
            } else {
                coord.remove_request_tracking(
                    pending.consumer,
                    PageDirection::Older,
                    pending.generation,
                );
                lost_pages.push((pending, None));
            }
        }
        if let Some(pending) = coord.newer_pending_dispatch.take() {
            cancelled_reads.push(ReadTrackMeta::Page {
                consumer: pending.consumer,
                direction: PageDirection::Newer,
                generation: pending.generation,
            });
            // C02: preserve original `pending.generation` verbatim when re-queueing!
            if coord.is_generation_valid(pending.consumer, PageDirection::Newer, pending.generation)
            {
                if let Some(replaced) = coord.push_queued_request(pending) {
                    coord.remove_request_tracking(
                        replaced.consumer,
                        PageDirection::Newer,
                        replaced.generation,
                    );
                    lost_pages.push((replaced, None));
                }
            } else {
                coord.remove_request_tracking(
                    pending.consumer,
                    PageDirection::Newer,
                    pending.generation,
                );
                lost_pages.push((pending, None));
            }
        }
        *ui.active_page_request.borrow_mut() = None;
    }

    for (req, sw_id) in lost_pages {
        effects.push(EffectRequest::EmitPageOutcome(failed_page_outcome(
            &req,
            sw_id,
            "事件通道 Lagged 溢出，在途分页回执已丢失",
        )));
    }

    ui.pending_backpressure.borrow_mut().retain(|entry| {
        !matches!(entry.command, UiCommand::LoadRemoteTranscriptPage { .. })
            && entry
                .read_track
                .as_ref()
                .is_none_or(|meta| !cancelled_reads.contains(meta))
    });

    // R2-04 P2-1 + P1-1: prune any tracked read or remote page commands emitted earlier in this
    // same batch (both in `effects` and in `outcome.commands`), keeping `command_read_metas` 1:1
    // aligned so zero read/remote-page commands can escape under the newly-armed fence!
    effects.retain(|eff| {
        !matches!(
            eff,
            EffectRequest::DispatchTrackedRead { .. }
                | EffectRequest::DispatchRemoteDisambiguationConfirm { .. }
        ) && !matches!(
            eff,
            EffectRequest::DispatchCommand(cmd)
                if matches!(**cmd, UiCommand::LoadRemoteTranscriptPage { .. })
        )
    });
    if outcome.command_read_metas.iter().any(Option::is_some)
        || outcome
            .commands
            .iter()
            .any(|cmd| matches!(cmd, UiCommand::LoadRemoteTranscriptPage { .. }))
    {
        let mut kept_cmds = Vec::with_capacity(outcome.commands.len());
        let mut kept_metas = Vec::with_capacity(outcome.command_read_metas.len());
        for (idx, cmd) in outcome.commands.drain(..).enumerate() {
            let meta = outcome
                .command_read_metas
                .get_mut(idx)
                .and_then(Option::take);
            if meta.is_none() && !matches!(cmd, UiCommand::LoadRemoteTranscriptPage { .. }) {
                kept_cmds.push(cmd);
                kept_metas.push(None);
            }
        }
        outcome.commands = kept_cmds;
        outcome.command_read_metas = kept_metas;
    }
}

/// Lifts the post-`Lagged` FIFO snapshot fence (and any `unconfirmed_live_channel_lag`) once
/// confirmed `InitialStateLoaded` is accepted:
/// - `SearchCoordinatorState` promotes immediately (never overwritten by `ThreadSelected`);
/// - `PageCoordinatorState` lifts old-reply isolation immediately, but sets
///   `deferred_until_active_reload_thread` whenever a local active thread still awaits
///   `PinnedThreadsHydrated` / `ThreadSelected(T)` reload so `T`'s transcript pagination is held
///   until `recovery.stage == RecoveryStage::Idle` and `T`'s tail page has landed (`R2-04`).
fn release_lagged_read_fence_and_promote(
    ui: &UiStore,
    recovery: &RecoveryCoordinator,
    outcome: &mut PumpStepOutcome,
) {
    let next_search = {
        let mut coord = ui.search_coordinator.borrow_mut();
        if !coord.is_read_isolated() {
            None
        } else {
            coord.lagged_fence_until_initial_snapshot = false;
            coord.unconfirmed_live_channel_lag = false;
            coord.fence_notice_active = false;
            coord.last_error = None;
            if !coord.is_busy() {
                if let Some(next) = coord.take_next_queued() {
                    coord.pending_dispatch = Some(next.clone());
                    *ui.active_search.borrow_mut() = Some(next.clone());
                    Some(next)
                } else {
                    *ui.active_search.borrow_mut() = None;
                    None
                }
            } else {
                None
            }
        }
    };
    if let Some(next) = next_search {
        let meta = ReadTrackMeta::Search {
            consumer: next.consumer,
            generation: next.generation,
        };
        outcome.push_tracked_read(
            UiCommand::SearchThreads {
                query: next.query,
                inbox_only: next.inbox_only,
                page: next.page,
                page_size: next.page_size,
            },
            meta,
        );
    }

    let pending_local_reload = recovery.pending_local_reload_thread().map(str::to_owned);
    let (next_pages, satisfied_dropped) = {
        let mut coord = ui.page_coordinator.borrow_mut();
        if !coord.is_read_isolated() {
            (Vec::new(), Vec::new())
        } else {
            coord.lagged_fence_until_initial_snapshot = false;
            coord.unconfirmed_live_channel_lag = false;
            coord.deferred_until_active_reload_thread = pending_local_reload;
            coord.fence_notice_active = false;
            coord.last_error = None;
            let dropped = if coord.deferred_until_active_reload_thread.is_none() {
                refresh_queued_transcript_cursors_from_model(ui, &mut coord, None)
            } else {
                Vec::new()
            };
            (promote_available_pages_locked(ui, &mut coord), dropped)
        }
    };
    if !satisfied_dropped.is_empty() {
        notify_failed_pages(
            ui,
            satisfied_dropped.into_iter().map(|r| (r, None)).collect(),
            "会话最新窗口已覆盖该分页目标，待派发请求已结束",
        );
    }
    for next in next_pages {
        let meta = ReadTrackMeta::Page {
            consumer: next.consumer,
            direction: next.direction,
            generation: next.generation,
        };
        outcome.push_tracked_read(build_page_command(&next), meta);
    }
}

/// Refreshes queued `PageConsumer::Transcript` cursors against the latest authoritative tail page
/// resident in `ui.model` once an active thread reload completes (`R2-04`, `P2-1`, `P2-2`),
/// dropping requests already satisfied by the newly landed tail page while promoting any
/// `extra_queued_*` successor and returning dropped requests for terminal notification.
fn refresh_queued_transcript_cursors_from_model(
    ui: &UiStore,
    coord: &mut crate::store::PageCoordinatorState,
    only_thread_id: Option<&str>,
) -> Vec<crate::store::ActivePageRequest> {
    let model = ui.model.borrow();
    let mut dropped = Vec::new();
    let drop_older = if let Some(ref mut req) = coord.queued_older_transcript
        && only_thread_id.is_none_or(|tid| req.thread_id == tid)
        && let Some(thr) = model.threads.iter().find(|t| t.id == req.thread_id)
        && let Some(earliest) = thr.earliest_loaded_seq
    {
        if let Some(target_seq) = req.until_seq
            && earliest <= target_seq
        {
            true
        } else {
            req.cursor_seq = earliest;
            false
        }
    } else {
        false
    };
    if drop_older {
        if let Some(req) = coord.queued_older_transcript.take() {
            coord.remove_request_tracking(req.consumer, req.direction, req.generation);
            dropped.push(req);
        }
        coord.queued_older_transcript = coord.extra_queued_older_transcript.pop_front();
    }

    let drop_newer = if let Some(ref mut req) = coord.queued_newer_transcript
        && only_thread_id.is_none_or(|tid| req.thread_id == tid)
        && let Some(thr) = model.threads.iter().find(|t| t.id == req.thread_id)
        && let Some(latest) = thr.latest_loaded_seq
    {
        if !thr.has_newer_history && latest >= req.cursor_seq {
            true
        } else {
            req.cursor_seq = latest;
            false
        }
    } else {
        false
    };
    if drop_newer {
        if let Some(req) = coord.queued_newer_transcript.take() {
            coord.remove_request_tracking(req.consumer, req.direction, req.generation);
            dropped.push(req);
        }
        coord.queued_newer_transcript = coord.extra_queued_newer_transcript.pop_front();
    }
    dropped
}

fn promote_available_pages_locked(
    ui: &UiStore,
    coord: &mut crate::store::PageCoordinatorState,
) -> Vec<crate::store::ActivePageRequest> {
    let mut promoted = Vec::new();
    if coord.older_in_flight.is_none()
        && coord.older_pending_dispatch.is_none()
        && let Some(next) = coord.take_next_queued(PageDirection::Older)
    {
        coord.older_pending_dispatch = Some(next.clone());
        promoted.push(next);
    }
    if coord.newer_in_flight.is_none()
        && coord.newer_pending_dispatch.is_none()
        && let Some(next) = coord.take_next_queued(PageDirection::Newer)
    {
        coord.newer_pending_dispatch = Some(next.clone());
        promoted.push(next);
    }
    *ui.active_page_request.borrow_mut() = coord
        .older_in_flight
        .clone()
        .or_else(|| coord.older_pending_dispatch.clone())
        .or_else(|| coord.newer_in_flight.clone())
        .or_else(|| coord.newer_pending_dispatch.clone());
    promoted
}

/// Synchronizes `page_coordinator.deferred_until_active_reload_thread` with `recovery`'s current
/// pending local reload target and promotes newly unfrozen transcript pagination with refreshed
/// cursors once active tail reload lands or recovery reaches `Idle` (`R2-04`).
fn sync_deferred_page_reload_and_promote(
    ui: &UiStore,
    recovery: &RecoveryCoordinator,
    outcome: &mut PumpStepOutcome,
) {
    let next_deferred = recovery.pending_local_reload_thread().map(str::to_owned);
    let (next_pages, satisfied_dropped) = {
        let mut coord = ui.page_coordinator.borrow_mut();
        if coord.is_read_isolated() {
            return;
        }
        let prev_deferred = coord.deferred_until_active_reload_thread.clone();
        if prev_deferred == next_deferred {
            return;
        }
        coord.deferred_until_active_reload_thread = next_deferred;
        let dropped = if let Some(ref prev_tid) = prev_deferred {
            refresh_queued_transcript_cursors_from_model(ui, &mut coord, Some(prev_tid))
        } else {
            Vec::new()
        };
        (promote_available_pages_locked(ui, &mut coord), dropped)
    };
    if !satisfied_dropped.is_empty() {
        notify_failed_pages(
            ui,
            satisfied_dropped.into_iter().map(|r| (r, None)).collect(),
            "会话最新窗口已覆盖该分页目标，待派发请求已结束",
        );
    }
    for next in next_pages {
        let meta = ReadTrackMeta::Page {
            consumer: next.consumer,
            direction: next.direction,
            generation: next.generation,
        };
        outcome.push_tracked_read(build_page_command(&next), meta);
    }
}

/// Synchronizes `page_coordinator.deferred_until_active_reload_thread` outside a pump batch (e.g.
/// when a user target switch via `recovery_target_hook` completes recovery to `Idle`) and
/// dispatches any newly unfrozen page requests directly (`R2-04`).
fn sync_deferred_page_reload_outside_batch(ui: &UiStore, recovery: &RecoveryCoordinator) {
    let next_deferred = recovery.pending_local_reload_thread().map(str::to_owned);
    let (next_pages, satisfied_dropped) = {
        let mut coord = ui.page_coordinator.borrow_mut();
        if coord.is_read_isolated() {
            return;
        }
        let prev_deferred = coord.deferred_until_active_reload_thread.clone();
        if prev_deferred == next_deferred {
            return;
        }
        coord.deferred_until_active_reload_thread = next_deferred;
        let dropped = if let Some(ref prev_tid) = prev_deferred {
            refresh_queued_transcript_cursors_from_model(ui, &mut coord, Some(prev_tid))
        } else {
            Vec::new()
        };
        (promote_available_pages_locked(ui, &mut coord), dropped)
    };
    if !satisfied_dropped.is_empty() {
        notify_failed_pages(
            ui,
            satisfied_dropped.into_iter().map(|r| (r, None)).collect(),
            "会话最新窗口已覆盖该分页目标，待派发请求已结束",
        );
    }
    for next in next_pages {
        let meta = ReadTrackMeta::Page {
            consumer: next.consumer,
            direction: next.direction,
            generation: next.generation,
        };
        let _ = dispatch_tracked_read_command(ui, build_page_command(&next), meta);
    }
}

/// Explicitly fails and clears any read requests held behind the post-`Lagged` fence when recovery
/// fails, times out, or disconnects back to `Idle` without ever obtaining `InitialStateLoaded`
/// (`R2-04`). Distinguishes true transport disconnects (which reset the channel) from live-channel
/// aborts (timeout/error), which keep `unconfirmed_live_channel_lag = true` so pre-`Lagged` replies
/// still sitting in Core's queue can never claim freshly issued reads!
fn fail_fenced_reads_on_recovery_abort(ui: &UiStore, operation: &str, reason: &str) {
    let (base_op, _) = super::recovery::parse_operation_and_target(operation);
    if base_op == "CoreDisconnected" {
        fail_all_reads_on_disconnect(ui, reason);
        return;
    }
    let any_fenced = ui
        .search_coordinator
        .borrow()
        .lagged_fence_until_initial_snapshot
        || ui
            .page_coordinator
            .borrow()
            .lagged_fence_until_initial_snapshot;
    if any_fenced {
        fail_reads_on_unconfirmed_recovery_abort(ui, reason);
    } else {
        // R-205f P2-2: if `InitialStateLoaded` already succeeded but `AwaitingPinnedHydration` or
        // `AwaitingActiveThreadReload` aborted (timeout/error), explicitly fail and drain any
        // Transcript pagination requests that were deferred for that thread instead of leaving
        // them silently stranded in the queue!
        let (failed_deferred, dropped_pages) = {
            let mut coord = ui.page_coordinator.borrow_mut();
            let deferred_tid = coord.deferred_until_active_reload_thread.take();
            let mut dropped_pages: Vec<(crate::store::ActivePageRequest, Option<String>)> =
                Vec::new();
            if let Some(ref tid) = deferred_tid {
                if coord
                    .queued_older_transcript
                    .as_ref()
                    .is_some_and(|req| req.thread_id == *tid)
                    && let Some(req) = coord.queued_older_transcript.take()
                {
                    coord.remove_request_tracking(req.consumer, req.direction, req.generation);
                    dropped_pages.push((req, None));
                    coord.queued_older_transcript = coord.extra_queued_older_transcript.pop_front();
                }
                let mut kept_extra_older = VecDeque::new();
                for req in std::mem::take(&mut coord.extra_queued_older_transcript) {
                    if req.thread_id == *tid {
                        coord.remove_request_tracking(req.consumer, req.direction, req.generation);
                        dropped_pages.push((req, None));
                    } else {
                        kept_extra_older.push_back(req);
                    }
                }
                coord.extra_queued_older_transcript = kept_extra_older;
                if coord
                    .queued_newer_transcript
                    .as_ref()
                    .is_some_and(|req| req.thread_id == *tid)
                    && let Some(req) = coord.queued_newer_transcript.take()
                {
                    coord.remove_request_tracking(req.consumer, req.direction, req.generation);
                    dropped_pages.push((req, None));
                    coord.queued_newer_transcript = coord.extra_queued_newer_transcript.pop_front();
                }
                let mut kept_extra_newer = VecDeque::new();
                for req in std::mem::take(&mut coord.extra_queued_newer_transcript) {
                    if req.thread_id == *tid {
                        coord.remove_request_tracking(req.consumer, req.direction, req.generation);
                        dropped_pages.push((req, None));
                    } else {
                        kept_extra_newer.push_back(req);
                    }
                }
                coord.extra_queued_newer_transcript = kept_extra_newer;
            }
            let dropped = !dropped_pages.is_empty();
            if dropped {
                coord.fence_notice_active = false;
                coord.last_error = Some(reason.to_owned());
                *ui.active_page_request.borrow_mut() = coord
                    .older_in_flight
                    .clone()
                    .or_else(|| coord.older_pending_dispatch.clone())
                    .or_else(|| coord.newer_in_flight.clone())
                    .or_else(|| coord.newer_pending_dispatch.clone());
            }
            (dropped, dropped_pages)
        };
        if failed_deferred {
            let mut dirty = DirtyFlags::default();
            dirty.workspace = true;
            dirty.transient = true;
            ui.commit_dirty(&dirty);
            notify_failed_pages(ui, dropped_pages, reason);
        }
    }

    // C07: when recovery aborts (error / timeout / retry exhaustion) on a still-live event
    // subscription channel after `Lagged`, unlock any stranded Core-accepted import into
    // `OutcomeUncertain` with 0 write replay, and refresh UI so uncertain interactions expose
    // their safe read-only verification entry without auto-unlocking or replaying writes!
    let (uncertain_import_batch, has_uncertain_interactions) = {
        let mut tr = ui.transient.borrow_mut();
        tr.pending_lag_reconcile_ticket = None;
        tr.pending_lag_hydrate_reconcile_ticket = None;
        tr.pending_lag_active_reload_ticket = None;
        let import_batch = if tr.import_lagged_while_in_flight {
            let seq = tr
                .accepted_in_flight_import_seq
                .take()
                .unwrap_or(tr.import_dispatch_seq);
            tr.import_lagged_while_in_flight = false;
            tr.last_import_dispatch_receipt = None;
            Some(seq)
        } else {
            None
        };
        (import_batch, !tr.uncertain_accepted_interactions.is_empty())
    };
    let mut abort_dirty = DirtyFlags::default();
    if let Some(batch_seq) = uncertain_import_batch {
        ui.record_import_uncertain_outcome(
            batch_seq,
            format!(
                "事件流重同步恢复中止（{reason}），已受理导入的执行结果未知；弹窗已解锁可安全退出，请核对会话列表或重新扫描后再操作"
            ),
        );
        abort_dirty.overlay = true;
        abort_dirty.transient = true;
    }
    if has_uncertain_interactions {
        abort_dirty.workspace = true;
        abort_dirty.transient = true;
    }
    if !abort_dirty.is_empty() {
        ui.commit_dirty(&abort_dirty);
    }
}

fn command_matches_active_target(
    cmd: &UiCommand,
    new_local: Option<&str>,
    new_remote: Option<(&str, &str)>,
) -> bool {
    match cmd {
        UiCommand::OpenRemoteThread {
            host_id, thread_id, ..
        } => new_remote.is_some_and(|(h, t)| h == host_id && t == thread_id),
        UiCommand::SelectThread { thread_id, .. }
        | UiCommand::SelectThreadAtSeq { thread_id, .. } => {
            new_remote.is_none() && new_local == Some(thread_id.as_str())
        }
        _ => true,
    }
}

fn prune_stale_target_commands(
    ui: &UiStore,
    effects: &mut Vec<EffectRequest>,
    commands: &mut Vec<UiCommand>,
    metas: &mut Vec<Option<ReadTrackMeta>>,
    new_local: Option<&str>,
    new_remote: Option<(&str, &str)>,
) {
    effects.retain(|eff| match eff {
        EffectRequest::DispatchCommand(cmd) => {
            let keep = command_matches_active_target(cmd, new_local, new_remote);
            if !keep
                && let UiCommand::OpenRemoteThread {
                    host_id, thread_id, ..
                } = &**cmd
            {
                ui.release_pending_effect_remote_open(host_id, thread_id);
            }
            keep
        }
        _ => true,
    });
    let mut kept_cmds = Vec::with_capacity(commands.len());
    let mut kept_metas = Vec::with_capacity(metas.len());
    for (idx, cmd) in commands.drain(..).enumerate() {
        let meta = metas.get_mut(idx).and_then(Option::take);
        if command_matches_active_target(&cmd, new_local, new_remote) {
            kept_cmds.push(cmd);
            kept_metas.push(meta);
        } else if let UiCommand::OpenRemoteThread {
            host_id, thread_id, ..
        } = &cmd
        {
            ui.release_pending_effect_remote_open(host_id, thread_id);
        }
    }
    *commands = kept_cmds;
    *metas = kept_metas;
}

fn take_plain_local_load(
    target_tid: &str,
    effects: &mut Vec<EffectRequest>,
    commands: &mut Vec<UiCommand>,
    metas: &mut Vec<Option<ReadTrackMeta>>,
) -> bool {
    let mut found = false;
    effects.retain(|eff| match eff {
        EffectRequest::DispatchCommand(cmd)
            if matches!(
                &**cmd,
                UiCommand::SelectThread { thread_id, .. }
                    | UiCommand::SelectThreadAtSeq { thread_id, .. }
                    if thread_id == target_tid
            ) =>
        {
            found = true;
            false
        }
        _ => true,
    });
    let mut kept_cmds = Vec::with_capacity(commands.len());
    let mut kept_metas = Vec::with_capacity(metas.len());
    for (idx, cmd) in commands.drain(..).enumerate() {
        let meta = metas.get_mut(idx).and_then(Option::take);
        if matches!(
            &cmd,
            UiCommand::SelectThread { thread_id, .. }
                | UiCommand::SelectThreadAtSeq { thread_id, .. }
                if thread_id == target_tid
        ) {
            found = true;
        } else {
            kept_cmds.push(cmd);
            kept_metas.push(meta);
        }
    }
    *commands = kept_cmds;
    *metas = kept_metas;
    found
}

fn take_plain_remote_load(
    ui: &UiStore,
    target_host: &str,
    target_tid: &str,
    effects: &mut Vec<EffectRequest>,
    commands: &mut Vec<UiCommand>,
    metas: &mut Vec<Option<ReadTrackMeta>>,
) -> bool {
    let mut found = false;
    effects.retain(|eff| match eff {
        EffectRequest::DispatchCommand(cmd)
            if matches!(
                &**cmd,
                UiCommand::OpenRemoteThread { host_id, thread_id, .. }
                    if host_id == target_host && thread_id == target_tid
            ) =>
        {
            ui.release_pending_effect_remote_open(target_host, target_tid);
            found = true;
            false
        }
        _ => true,
    });
    let mut kept_cmds = Vec::with_capacity(commands.len());
    let mut kept_metas = Vec::with_capacity(metas.len());
    for (idx, cmd) in commands.drain(..).enumerate() {
        let meta = metas.get_mut(idx).and_then(Option::take);
        if matches!(
            &cmd,
            UiCommand::OpenRemoteThread { host_id, thread_id, .. }
                if host_id == target_host && thread_id == target_tid
        ) {
            ui.release_pending_effect_remote_open(target_host, target_tid);
            found = true;
        } else {
            kept_cmds.push(cmd);
            kept_metas.push(meta);
        }
    }
    *commands = kept_cmds;
    *metas = kept_metas;
    found
}

fn dedup_plain_loads_covered_by_recovery(
    ui: &UiStore,
    recovery_commands: &[RecoveryCommand],
    effects: &mut Vec<EffectRequest>,
    commands: &mut Vec<UiCommand>,
    metas: &mut Vec<Option<ReadTrackMeta>>,
) {
    for rcmd in recovery_commands {
        match &rcmd.target {
            RecoveryTarget::LocalThread(tid) => {
                let _ = take_plain_local_load(tid, effects, commands, metas);
            }
            RecoveryTarget::RemoteThread { host_id, thread_id } => {
                let _ = take_plain_remote_load(ui, host_id, thread_id, effects, commands, metas);
            }
            RecoveryTarget::InitialSnapshot | RecoveryTarget::PinnedHydration => {}
        }
    }
}

/// Commands, generation-tagged recovery commands, resync flags, explicit budget-hit signal, and
/// budget-overflow frames emitted by one [`PumpDriver::process_stamped_frames_with_budget`] step (`F4`, `F8`, `R2-07`).
#[derive(Debug, Default)]
pub struct PumpStepOutcome {
    pub needs_ack_resync: bool,
    pub post_ack_commands: Vec<RecoveryCommand>,
    pub recovery_commands: Vec<RecoveryCommand>,
    pub commands: Vec<UiCommand>,
    /// Parallel tracking metadata for single-flight read commands in [`Self::commands`] (`R2-04`).
    pub command_read_metas: Vec<Option<ReadTrackMeta>>,
    /// Protected interaction reconciliation reads `(ticket, local_thread_ids, remote_targets)` (`C04`, `C06`).
    pub solicited_reconciles: Vec<(u64, Vec<String>, Vec<(String, Option<String>, String)>)>,
    pub unprocessed_frames: Vec<SubscriberFrame<SequencedEvent>>,
    pub unprocessed_stamped_frames: Vec<(SubscriberFrame<SequencedEvent>, Instant)>,
    pub processed_frames: usize,
    /// `true` whenever the turn hit either `max_frames` (128) OR `budget` (2 ms) (`R2-07`).
    pub hit_budget: bool,
}

impl PumpStepOutcome {
    pub fn push_command(&mut self, cmd: UiCommand) {
        self.commands.push(cmd);
        self.command_read_metas.push(None);
    }

    pub fn push_tracked_read(&mut self, cmd: UiCommand, meta: ReadTrackMeta) {
        self.commands.push(cmd);
        self.command_read_metas.push(Some(meta));
    }
}

/// Returns `true` when the production pump loop must explicitly yield to the NSH engine (`R2-07`).
///
/// Yields both when local `overflow` is non-empty AND when `outcome.hit_budget` is `true`
/// (covering exact 128-frame fast bursts or final-item timeouts where `overflow` is empty!).
pub const fn should_yield_after_pump_step(overflow_len: usize, outcome: &PumpStepOutcome) -> bool {
    overflow_len > 0 || outcome.hit_budget
}

/// Evaluates the bounded initial-snapshot startup watchdog (`F4`, `R2-05`).
///
/// - If `initial_state_loaded` is already `true` or shutdown has started -> no-op (`false`).
/// - If `core.is_running()` is `false` -> records explicit startup failure + Toast (`false`).
/// - First timeout with `core.is_running() == true` -> dispatches ONE bounded `LoadInitialState`
///   retry and marks `startup_retry_dispatched = true` (`true`).
/// - Second timeout after retry still got no snapshot -> surfaces retryable timeout error (`false`).
pub fn evaluate_initial_snapshot_watchdog(ui: &UiStore) -> bool {
    if *ui.initial_state_loaded.borrow() || *ui.shutdown_closing.borrow() {
        return false;
    }
    let core_alive = ui.core.as_ref().is_some_and(|c| c.is_running()) || {
        #[cfg(test)]
        {
            ui.command_sink.borrow().is_some()
        }
        #[cfg(not(test))]
        {
            false
        }
    };
    if !core_alive {
        let msg = "后台核心启动失败或已提前退出，未能加载初始状态".to_owned();
        record_startup_watchdog_error(ui, "startup-initial-snapshot-failed", msg);
        return false;
    }
    let already_retried = {
        let mut retried = ui.startup_retry_dispatched.borrow_mut();
        let prev = *retried;
        *retried = true;
        prev
    };
    if already_retried {
        let msg = "启动重试后仍未收到初始状态快照，请检查后台核心或点击重试".to_owned();
        record_startup_watchdog_error(ui, "startup-initial-snapshot-timeout", msg);
        return false;
    }
    let _ = dispatch_core_command(
        ui,
        UiCommand::LoadInitialState {
            thread_page_size: DEFAULT_THREAD_SEARCH_PAGE_SIZE,
        },
    );
    true
}

fn record_startup_watchdog_error(ui: &UiStore, dedup_key: &str, msg: String) {
    ui.transient.borrow_mut().startup_error = Some(msg.clone());
    ui.signals.recovery_error.set(Some(msg.clone()));
    let id = ui.toast.borrow_mut().show_deduped(
        dedup_key,
        ToastTone::Error,
        msg,
        TOAST_DEFAULT_DURATION,
        Instant::now(),
    );
    ui.signals.toast_action.set(None);
    ui.schedule_toast_expiry(id, TOAST_DEFAULT_DURATION);
    let mut dirty = DirtyFlags::default();
    dirty.app = true;
    dirty.transient = true;
    dirty.toast = true;
    ui.commit_dirty(&dirty);
}

/// Installs the live [`CoreIngress`] startup handshake, spawns the single-consumer NSH async
/// event pump, and arms the bounded two-stage initial-snapshot watchdog under `ui.app_owner`.
pub fn install_core_pump(ingress: CoreIngress, ui: Rc<UiStore>) {
    let prefs = ui.preferences.get_untracked();
    let disable_polling = *ui.automation_disable_polling.borrow();
    for cmd in build_startup_commands_with_options(&prefs, disable_polling) {
        let _ = dispatch_core_command(&ui, cmd);
    }
    spawn_event_pump(ingress.events, Rc::clone(&ui));

    // Bounded initial-snapshot watchdog (`F4`, `R2-05`): retries once at 6 s, then surfaces a
    // retryable timeout error at 12 s if Core still never replies.
    let ui_weak = Rc::downgrade(&ui);
    ui.app_owner.run(|| {
        spawn(async move {
            timer(INITIAL_SNAPSHOT_TIMEOUT).await;
            let retry_dispatched = if let Some(ui_live) = ui_weak.upgrade() {
                evaluate_initial_snapshot_watchdog(&ui_live)
            } else {
                false
            };
            if retry_dispatched {
                timer(INITIAL_SNAPSHOT_TIMEOUT).await;
                if let Some(ui_live) = ui_weak.upgrade() {
                    let _ = evaluate_initial_snapshot_watchdog(&ui_live);
                }
            }
        });
    });
}

/// Installs the full set of `PumpDriver` recovery & read-resync hooks onto `ui` (`R2-04`, `R2-05`).
/// Shared verbatim between `spawn_event_pump` and deterministic tests so hook wiring never diverges.
pub(crate) fn install_driver_recovery_hooks(
    driver: &Rc<RefCell<PumpDriver>>,
    ui: &Rc<UiStore>,
    recovery_timeout_task: Option<&Rc<RefCell<Option<Spawned<()>>>>>,
) {
    // Register recovery target update hook using `Weak<UiStore>` so user thread switches during
    // active recovery refresh the expected reload target immediately (or remain buffered in
    // `pending_recovery_target` if `PumpDriver` is momentarily borrowed; `F4`, `R2-05`).
    {
        let drv_target = Rc::clone(driver);
        let ui_weak = Rc::downgrade(ui);
        *ui.recovery_target_hook.borrow_mut() = Some(Rc::new(move |local, local_seq, remote| {
            let sync_recovery = if let Ok(mut drv) = drv_target.try_borrow_mut() {
                drv.recovery.update_user_target(local, local_seq, remote);
                Some(drv.recovery.clone())
            } else {
                None
            };
            if let Some(rec_snap) = sync_recovery
                && let Some(ui_live) = ui_weak.upgrade()
            {
                *ui_live.pending_recovery_target.borrow_mut() = None;
                sync_deferred_page_reload_outside_batch(&ui_live, &rec_snap);
            }
        }));
    }

    // R2-05: read-only active-reload metadata query hook so ordinary `SelectThread` /
    // `SelectThreadAtSeq` / `OpenRemoteThread` switches mid-recovery attach matching
    // `RecoveryCommandMeta` and participate in unified acceptance & backpressure tracking.
    {
        let drv_meta = Rc::clone(driver);
        *ui.recovery_active_reload_meta_hook.borrow_mut() = Some(Rc::new(move |_ui| {
            drv_meta
                .try_borrow()
                .ok()
                .and_then(|drv| drv.recovery.active_reload_meta())
        }));
    }

    // R2-05: register recovery metadata validator, accept tracker, backpressure tracker, and
    // failure hook so queued backpressure retries always respect generation/phase/target and
    // report exhaustion/disconnect.
    {
        let drv_val = Rc::clone(driver);
        *ui.recovery_validator_hook.borrow_mut() = Some(Rc::new(move |meta| {
            drv_val
                .try_borrow()
                .is_ok_and(|drv| drv.recovery.is_meta_valid(meta))
        }));
    }
    {
        let drv_acc = Rc::clone(driver);
        *ui.recovery_accepted_hook.borrow_mut() = Some(Rc::new(move |meta| {
            if let Ok(mut drv) = drv_acc.try_borrow_mut() {
                drv.recovery.record_command_accepted(meta);
            }
        }));
    }
    {
        let drv_bp = Rc::clone(driver);
        *ui.recovery_backpressured_hook.borrow_mut() = Some(Rc::new(move |meta| {
            if let Ok(mut drv) = drv_bp.try_borrow_mut() {
                drv.recovery.record_command_backpressured(meta);
            }
        }));
    }
    {
        let drv_fail = Rc::clone(driver);
        let ui_weak = Rc::downgrade(ui);
        *ui.recovery_failure_hook.borrow_mut() = Some(Rc::new(move |operation, message| {
            let Some(ui_live) = ui_weak.upgrade() else {
                return;
            };
            if let Ok(mut drv) = drv_fail.try_borrow_mut() {
                let isolated = drv.recovery.isolated_targets();
                if let Some(err) = drv.recovery.on_recovery_failure(operation, message) {
                    fail_fenced_reads_on_recovery_abort(&ui_live, operation, &err);
                    let mut dirty = DirtyFlags::default();
                    mark_isolated_targets_needs_reload(&ui_live, isolated, &mut dirty);
                    ui_live.signals.recovery_error.set(Some(err));
                    dirty.app = true;
                    ui_live.commit_dirty(&dirty);
                }
            }
        }));
    }

    // C04 + E04: arm a target-scoped `Idle` `PinnedThreadsHydrated` permit inside
    // `RecoveryCoordinator` strictly when Core accepts a solicited reconcile hydration command.
    {
        let drv_sol = Rc::clone(driver);
        *ui.solicited_hydrate_accepted_hook.borrow_mut() = Some(Rc::new(move |ticket| {
            if let Ok(mut drv) = drv_sol.try_borrow_mut() {
                drv.recovery.arm_accepted_idle_hydrate_ticket(ticket);
            }
        }));
    }
    {
        let drv_sol_permit = Rc::clone(driver);
        *ui.solicited_hydrate_permit_accepted_hook.borrow_mut() = Some(Rc::new(move |permit| {
            if let Ok(mut drv) = drv_sol_permit.try_borrow_mut() {
                drv.recovery.arm_accepted_idle_hydrate_permit(permit);
            }
        }));
    }

    // R2-04: trigger a controlled `LoadInitialState` recovery resync whenever a fresh read is
    // requested while `unconfirmed_live_channel_lag` is armed after an unconfirmed recovery abort.
    {
        let drv_resync = Rc::clone(driver);
        let timeout_opt = recovery_timeout_task.map(Rc::clone);
        let ui_weak = Rc::downgrade(ui);
        *ui.read_resync_hook.borrow_mut() = Some(Rc::new(move |ui_ref| {
            let rcmd = if let Ok(mut drv) = drv_resync.try_borrow_mut() {
                drv.request_unconfirmed_read_resync(ui_ref)
            } else {
                None
            };
            if let Some(rcmd) = rcmd {
                let _ = dispatch_recovery_command(ui_ref, rcmd);
                if let (Some(timeout_slot), Some(ui_live)) =
                    (timeout_opt.as_ref(), ui_weak.upgrade())
                {
                    sync_recovery_timeout_timer(&drv_resync, timeout_slot, &ui_live);
                }
            }
        }));
    }
}

/// Spawns the zero-idle-redraw NSH event pump consuming `rx` on the engine thread.
pub fn spawn_event_pump(rx: EventSubscription<SequencedEvent>, ui: Rc<UiStore>) {
    let driver = Rc::new(RefCell::new(PumpDriver::new()));
    let tail_task: Rc<RefCell<Option<Spawned<()>>>> = Rc::new(RefCell::new(None));
    let retry_task: Rc<RefCell<Option<Spawned<()>>>> = Rc::new(RefCell::new(None));
    let toast_task: Rc<RefCell<Option<Spawned<()>>>> = Rc::new(RefCell::new(None));
    let recovery_timeout_task: Rc<RefCell<Option<Spawned<()>>>> = Rc::new(RefCell::new(None));

    // Register synchronous flush hook using `Weak<UiStore>` and `try_borrow_mut` to prevent
    // reference cycles and re-entrant `PumpDriver` borrow panics during shutdown (`F3`).
    {
        let drv_flush = Rc::clone(&driver);
        let ui_weak = Rc::downgrade(&ui);
        *ui.pump_flush_hook.borrow_mut() = Some(Rc::new(move || {
            let Some(ui_live) = ui_weak.upgrade() else {
                return;
            };
            if let Ok(mut drv) = drv_flush.try_borrow_mut() {
                let mut dirty = DirtyFlags::default();
                drv.flush_all_streams(&ui_live, &mut dirty);
                ui_live.commit_dirty(&dirty);
            }
        }));
    }

    install_driver_recovery_hooks(&driver, &ui, Some(&recovery_timeout_task));

    // Register backpressure retry hook using `Weak<UiStore>` and App root owner (`F3`).
    {
        let retry_hook = Rc::clone(&retry_task);
        let ui_weak = Rc::downgrade(&ui);
        *ui.backpressure_retry_hook.borrow_mut() = Some(Rc::new(move || {
            if let Some(ui_live) = ui_weak.upgrade() {
                arm_backpressure_retry_if_needed(&retry_hook, &ui_live);
            }
        }));
    }

    // Register single-shot Toast expiry hook (`prune_expired`) under App root owner (`F3`).
    {
        let toast_hook = Rc::clone(&toast_task);
        let ui_weak = Rc::downgrade(&ui);
        *ui.toast_expiry_hook.borrow_mut() = Some(Rc::new(move |toast_id, duration| {
            let Some(ui_live) = ui_weak.upgrade() else {
                return;
            };
            if let Some(prev) = toast_hook.borrow_mut().take() {
                prev.cancel();
            }
            let slot_c = Rc::clone(&toast_hook);
            let ui_inner = Rc::downgrade(&ui_live);
            let spawned = ui_live.app_owner.run(|| {
                spawn(async move {
                    timer(duration).await;
                    if let Some(store) = ui_inner.upgrade() {
                        let current_matches = store
                            .toast
                            .borrow()
                            .current()
                            .is_some_and(|item| item.id == toast_id);
                        if current_matches && store.toast.borrow_mut().prune_expired(Instant::now())
                        {
                            store.signals.toast_action.set(None);
                            let mut dirty = DirtyFlags::default();
                            dirty.toast = true;
                            store.commit_dirty(&dirty);
                        }
                    }
                    let _ = slot_c.borrow_mut().take();
                })
            });
            *toast_hook.borrow_mut() = Some(spawned);
        }));
    }

    let driver_loop = Rc::clone(&driver);
    let tail_loop = Rc::clone(&tail_task);
    let retry_loop = Rc::clone(&retry_task);
    let toast_loop = Rc::clone(&toast_task);
    let recovery_timeout_loop = Rc::clone(&recovery_timeout_task);
    let ui_loop = Rc::clone(&ui);

    ui.app_owner.run(|| {
        spawn(async move {
            let mut overflow: VecDeque<(SubscriberFrame<SequencedEvent>, Instant)> =
                VecDeque::new();

            loop {
                if driver_loop.borrow().stopped {
                    break;
                }

                // 1. Sleep strictly on `rx.recv_async().await` when idle (zero polling); stamp
                //    exact dequeue `Instant` immediately upon receiving each frame (`R2-07`).
                let first = if let Some(front) = overflow.pop_front() {
                    front
                } else {
                    match rx.recv_async().await {
                        Some(frame) => (frame, Instant::now()),
                        None => {
                            driver_loop
                                .borrow_mut()
                                .handle_event_channel_closed(&ui_loop);
                            break;
                        }
                    }
                };

                // 2. Pull up to `PUMP_MAX_BATCH_FRAMES` frames carrying exact dequeue timestamps.
                let mut batch_frames = Vec::with_capacity(32);
                batch_frames.push(first);
                while batch_frames.len() < PUMP_MAX_BATCH_FRAMES {
                    if let Some(front) = overflow.pop_front() {
                        batch_frames.push(front);
                    } else if let Some(next) = rx.try_recv() {
                        batch_frames.push((next, Instant::now()));
                    } else {
                        break;
                    }
                }

                // 3. Process batch under short RefCell borrow enforcing BOTH frame & 2ms
                //    reduction budget (`F8`, `R2-07`). Preserve original dequeue timestamps on
                //    unprocessed frames pushed back to FIFO front!
                let mut outcome = {
                    let mut drv = driver_loop.borrow_mut();
                    let now_ms = drv.now_ms();
                    drv.process_stamped_frames_with_budget(
                        &ui_loop,
                        batch_frames,
                        now_ms,
                        PUMP_MAX_BATCH_FRAMES,
                        PUMP_BATCH_BUDGET,
                    )
                };
                let unprocessed = std::mem::take(&mut outcome.unprocessed_stamped_frames);
                if !unprocessed.is_empty() {
                    for stamped in unprocessed.into_iter().rev() {
                        overflow.push_front(stamped);
                    }
                }
                let need_yield = should_yield_after_pump_step(overflow.len(), &outcome);

                // 4. R2-06: final verification that no pending recovery target remains buffered
                //    before dispatching commands, then execute `ack_resync()` strictly BEFORE
                //    post-ack recovery commands (`F4`, `R2-05`, `R2-06`).
                {
                    let mut drv = driver_loop.borrow_mut();
                    let mut empty_effects = Vec::new();
                    drv.consume_pending_recovery_target_in_batch(
                        &ui_loop,
                        &mut empty_effects,
                        &mut outcome,
                    );
                }
                if outcome.needs_ack_resync {
                    rx.ack_resync();
                    for rcmd in outcome.post_ack_commands {
                        if driver_loop.borrow().recovery.is_command_valid(&rcmd) {
                            let _ = dispatch_recovery_command(&ui_loop, rcmd);
                        }
                    }
                }
                for rcmd in outcome.recovery_commands {
                    if driver_loop.borrow().recovery.is_command_valid(&rcmd) {
                        let _ = dispatch_recovery_command(&ui_loop, rcmd);
                    }
                }
                let read_metas = outcome.command_read_metas;
                for (idx, cmd) in outcome.commands.into_iter().enumerate() {
                    if let Some(meta) = read_metas.get(idx).and_then(|m| m.clone()) {
                        let _ = dispatch_tracked_read_command(&ui_loop, cmd, meta);
                    } else {
                        let _ = dispatch_core_command(&ui_loop, cmd);
                    }
                }
                for (ticket, local_thread_ids, remote_targets) in outcome.solicited_reconciles {
                    dispatch_solicited_interaction_reconcile(
                        &ui_loop,
                        ticket,
                        local_thread_ids,
                        remote_targets,
                    );
                }

                // 5. Arm/cancel bounded per-stage runtime recovery timeout (`R2-05`).
                sync_recovery_timeout_timer(&driver_loop, &recovery_timeout_loop, &ui_loop);

                // 6. Retry any backpressured commands on pump turns and arm bounded timer (`P1-6`, `R2-02`, `P2-03`).
                if !*ui_loop.transport_disconnected.borrow()
                    && !ui_loop.pending_backpressure.borrow().is_empty()
                {
                    let _ = retry_backpressured_commands(&ui_loop);
                    arm_backpressure_retry_if_needed(&retry_loop, &ui_loop);
                }

                // 7. Arm single tail flush timer when buffered text exists (never pushed back per token).
                arm_tail_timer_if_needed(&driver_loop, &tail_loop, &ui_loop);

                if driver_loop.borrow().stopped {
                    break;
                }

                // 8. Explicitly yield via timer (never RAF, so hidden windows keep draining)
                //    whenever overflow remains OR the 128-frame / 2ms budget was hit (`R2-07`).
                if need_yield {
                    timer(PUMP_YIELD_DELAY).await;
                }
            }

            if let Some(task) = tail_loop.borrow_mut().take() {
                task.cancel();
            }
            if let Some(task) = retry_loop.borrow_mut().take() {
                task.cancel();
            }
            if let Some(task) = toast_loop.borrow_mut().take() {
                task.cancel();
            }
            if let Some(task) = recovery_timeout_loop.borrow_mut().take() {
                task.cancel();
            }
            let mut dirty = DirtyFlags::default();
            driver_loop
                .borrow_mut()
                .flush_all_streams(&ui_loop, &mut dirty);
            ui_loop.commit_dirty(&dirty);
        });
    });
}

fn sync_recovery_timeout_timer(
    driver: &Rc<RefCell<PumpDriver>>,
    timeout_task: &Rc<RefCell<Option<Spawned<()>>>>,
    ui: &Rc<UiStore>,
) {
    if let Some(prev) = timeout_task.borrow_mut().take() {
        prev.cancel();
    }
    let initial_deadline = driver.borrow().recovery.stage_deadline();
    let Some(mut deadline) = initial_deadline else {
        return;
    };
    let drv_c = Rc::clone(driver);
    let slot_c = Rc::clone(timeout_task);
    let ui_weak = Rc::downgrade(ui);
    let spawned = ui.app_owner.run(|| {
        spawn(async move {
            loop {
                let wait = deadline
                    .saturating_duration_since(Instant::now())
                    .max(Duration::from_millis(1));
                timer(wait).await;
                let Some(ui_live) = ui_weak.upgrade() else {
                    break;
                };
                if *ui_live.shutdown_closing.borrow() {
                    break;
                }
                let next_deadline = if let Ok(mut drv) = drv_c.try_borrow_mut() {
                    if drv
                        .check_recovery_timeout(&ui_live, Instant::now())
                        .is_some()
                    {
                        None
                    } else {
                        // P2-10: if the timer woke slightly early (`now < deadline`) while still
                        // recovering, reschedule for the remaining duration (min 1ms) so
                        // `RecoveryTimeout` is never silently lost!
                        drv.recovery.stage_deadline()
                    }
                } else {
                    Some(Instant::now() + Duration::from_millis(1))
                };
                match next_deadline {
                    Some(rem_deadline) => deadline = rem_deadline,
                    None => break,
                }
            }
            let _ = slot_c.borrow_mut().take();
        })
    });
    *timeout_task.borrow_mut() = Some(spawned);
}

fn arm_backpressure_retry_if_needed(
    retry_task: &Rc<RefCell<Option<Spawned<()>>>>,
    ui: &Rc<UiStore>,
) {
    // R2-02 / P2-03: stop timer spinning when transport is disconnected OR all remaining entries
    // are blocked behind a waiting-manual head.
    if *ui.transport_disconnected.borrow() {
        if let Some(prev) = retry_task.borrow_mut().take() {
            prev.cancel();
        }
        return;
    }
    let manual_blocked = !ui.exhausted_backpressure.borrow().is_empty();
    let has_auto_retryable = ui
        .pending_backpressure
        .borrow()
        .iter()
        .any(|e| e.idempotent || !manual_blocked);
    if !has_auto_retryable || retry_task.borrow().is_some() {
        return;
    }
    let slot_c = Rc::clone(retry_task);
    let ui_weak = Rc::downgrade(ui);
    // Strictly spawn under `ui.app_owner` so closing a window never cancels the retry timer (`F3`).
    let spawned = ui.app_owner.run(|| {
        spawn(async move {
            loop {
                timer(BACKPRESSURE_RETRY_DELAY).await;
                let Some(ui_live) = ui_weak.upgrade() else {
                    break;
                };
                if *ui_live.shutdown_closing.borrow() || *ui_live.transport_disconnected.borrow() {
                    break;
                }
                let _ = retry_backpressured_commands(&ui_live);
                if *ui_live.transport_disconnected.borrow() {
                    break;
                }
                let still_manual_blocked = !ui_live.exhausted_backpressure.borrow().is_empty();
                let still_auto_retryable = ui_live
                    .pending_backpressure
                    .borrow()
                    .iter()
                    .any(|e| e.idempotent || !still_manual_blocked);
                if !still_auto_retryable {
                    break;
                }
            }
            let _ = slot_c.borrow_mut().take();
        })
    });
    *retry_task.borrow_mut() = Some(spawned);
}

fn arm_tail_timer_if_needed(
    driver: &Rc<RefCell<PumpDriver>>,
    tail_task: &Rc<RefCell<Option<Spawned<()>>>>,
    ui: &Rc<UiStore>,
) {
    let (has_pending, delay_ms, generation) = {
        let mut drv = driver.borrow_mut();
        if !drv.has_pending_stream() {
            if let Some(task) = tail_task.borrow_mut().take() {
                task.cancel();
            }
            return;
        }
        if tail_task.borrow().is_some() {
            return;
        }
        let now_ms = drv.now_ms();
        let delay = drv.next_flush_delay_ms(now_ms).unwrap_or(16).max(1);
        drv.tail_timer_generation = drv.tail_timer_generation.saturating_add(1);
        (true, delay, drv.tail_timer_generation)
    };

    if !has_pending {
        return;
    }

    let drv_c = Rc::clone(driver);
    let slot_c = Rc::clone(tail_task);
    let ui_weak = Rc::downgrade(ui);

    let spawned = ui.app_owner.run(|| {
        spawn(async move {
            let mut wait_ms = delay_ms;
            loop {
                timer(Duration::from_millis(wait_ms)).await;
                let Some(ui_live) = ui_weak.upgrade() else {
                    break;
                };
                let next_wait = {
                    let mut drv = drv_c.borrow_mut();
                    if drv.stopped || drv.tail_timer_generation != generation {
                        None
                    } else {
                        let now_ms = drv.now_ms();
                        let _ = drv.poll_tail_flush(&ui_live, now_ms);
                        if drv.has_pending_stream() {
                            Some(drv.next_flush_delay_ms(now_ms).unwrap_or(1).max(1))
                        } else {
                            None
                        }
                    }
                };
                match next_wait {
                    Some(rem) => wait_ms = rem,
                    None => break,
                }
            }
            let _ = slot_c.borrow_mut().take();
        })
    });

    *tail_task.borrow_mut() = Some(spawned);
}

/// Spawns the live system tray command consumer under `ui.app_owner` (`R-204` note 1, `F1`).
///
/// Never calls `set_tray` directly: all tray registration/updates are owned exclusively by the
/// App root's single reactive tray synchronization effect (`F1`).
pub fn spawn_tray_pump(
    tray_rx: flume::Receiver<TrayCommand>,
    ui: Rc<UiStore>,
    on_restore_workbench: Rc<dyn Fn()>,
) {
    let ui_for_task = Rc::clone(&ui);
    ui.app_owner.run(|| {
        spawn(async move {
            while let Ok(cmd) = tray_rx.recv_async().await {
                match cmd {
                    TrayCommand::OpenWorkbench => {
                        batch(|| {
                            ui_for_task.signals.main_window_hidden.set(false);
                            ui_for_task.signals.workbench_open.set(true);
                        });
                        on_restore_workbench();
                    }
                    TrayCommand::ToggleBackgroundHostMode => {
                        handle_intent(&ui_for_task, UiIntent::ToggleBackgroundMode);
                    }
                    TrayCommand::QuitCompletely => {
                        handle_intent(&ui_for_task, UiIntent::ExplicitQuit);
                        break;
                    }
                }
            }
        });
    });
}

#[cfg(test)]
mod wave2b_r2_tests {
    use super::*;
    use nsh_core::element::{Runtime, create_root};
    use std::cell::Cell;
    use workbench_core::command::{CommandSendError, SendDisposition};
    use workbench_core::layout::WindowChromeMode;
    use workbench_core::model::{
        ActiveRemoteThreadState, HarnessKind, SequencedTranscriptItem, ThreadRunState,
        ThreadSummary, TranscriptItem, TranscriptPage, TurnMetrics, WorkbenchStore,
    };
    use workbench_core::peer::{RemoteResyncReason, RemoteThreadSummary};
    use workbench_core::theme::ThemeMode;

    use crate::bridge::dispatch::{
        MAX_IDEMPOTENT_BACKPRESSURE_RETRIES, dispatch_tracked_read_command,
    };
    use crate::contracts::PageConsumer;
    use crate::contracts::ports::{PageOutcomeKind, PageOutcomeNotice};
    use crate::store::PreflightRequestContext;
    use crate::theme::UiPreferences;

    fn make_local_thread_with_window(id: &str, start_seq: i64, end_seq: i64) -> ThreadSummary {
        let transcript: Vec<TranscriptItem> = (start_seq..=end_seq)
            .map(|seq| {
                TranscriptItem::assistant(
                    format!("{id}-m-{seq}"),
                    format!("msg {seq}"),
                    "刚刚",
                    false,
                )
            })
            .collect();
        ThreadSummary {
            id: id.to_owned(),
            workspace_id: "ws-1".to_owned(),
            title: format!("会话 {id}"),
            harness: HarnessKind::Codex,
            native_session_id: None,
            model_id: None,
            thinking_level: None,
            state: ThreadRunState::Idle,
            updated_label: "刚刚".to_owned(),
            updated_at_ms: 1_700_000_000_000,
            turn_metrics: TurnMetrics::empty(),
            pending_interactions: Vec::new(),
            transcript,
            archived_history_pages: Vec::new(),
            total_transcript_items: 100,
            earliest_loaded_seq: Some(start_seq),
            latest_loaded_seq: Some(end_seq),
            has_older_history: true,
            has_newer_history: false,
            transcript_loaded: true,
            turn_changes: Vec::new(),
            has_unread_changes: false,
            parent_thread_id: None,
            delegation_request_id: None,
            delegation_phase: None,
            permission_mode: None,
        }
    }

    fn make_seq_items(
        prefix: &str,
        range: std::ops::RangeInclusive<i64>,
    ) -> Vec<SequencedTranscriptItem> {
        range
            .map(|seq| SequencedTranscriptItem {
                item_seq: seq,
                item: TranscriptItem::assistant(
                    format!("{prefix}-m-{seq}"),
                    format!("body {seq}"),
                    "刚刚",
                    false,
                ),
            })
            .collect()
    }

    fn make_ui(model: WorkbenchStore) -> Rc<UiStore> {
        Rc::new(UiStore::new(
            model,
            None,
            UiPreferences::default(),
            ThemeMode::Dark,
            WindowChromeMode::Native,
            1280.0,
            800.0,
            false,
            None,
            false,
            false,
        ))
    }

    struct LocalPrefsTestGuard {
        _lock: std::sync::MutexGuard<'static, ()>,
        saved: crate::theme::UiPreferences,
    }

    impl LocalPrefsTestGuard {
        fn acquire() -> Self {
            let lock = crate::theme::preferences::test_preferences_lock();
            let saved = crate::theme::current_ui_preferences();
            crate::theme::preferences::reset_test_ui_preferences(
                crate::theme::UiPreferences::default(),
            );
            Self { _lock: lock, saved }
        }
    }

    impl Drop for LocalPrefsTestGuard {
        fn drop(&mut self) {
            crate::theme::preferences::reset_test_ui_preferences(self.saved.clone());
        }
    }

    #[test]
    fn b01_concurrent_multi_thread_pages_land_in_fifo_order_without_generation_clobber() {
        let _prefs_guard = LocalPrefsTestGuard::acquire();
        let rt = Runtime::default();
        let _entered = rt.enter();
        let (owner, ()) = create_root(|| {
            let mut model = WorkbenchStore::empty_state();
            model
                .threads
                .push(make_local_thread_with_window("thr-a", 50, 59));
            model
                .threads
                .push(make_local_thread_with_window("thr-b", 50, 59));
            model
                .threads
                .push(make_local_thread_with_window("thr-c", 50, 59));
            model.active_thread_id = Some("thr-a".to_owned());

            let ui = make_ui(model);
            let sent = Rc::new(RefCell::new(Vec::<UiCommand>::new()));
            let s_c = Rc::clone(&sent);
            *ui.command_sink.borrow_mut() = Some(Rc::new(move |cmd| {
                s_c.borrow_mut().push(cmd);
                Ok(SendDisposition::Queued)
            }));

            let notices = Rc::new(RefCell::new(Vec::<PageOutcomeNotice>::new()));
            let n_c = Rc::clone(&notices);
            ui.page_outcomes.subscribe(move |_, notice| {
                n_c.borrow_mut().push(notice.clone());
            });

            // A -> in_flight (gen 1), B -> queued head (gen 2), C -> extra FIFO tail (gen 3),
            // duplicate A -> deduplicated (zero extra send / queue entry).
            for tid in ["thr-a", "thr-b", "thr-c", "thr-a"] {
                handle_intent(
                    &ui,
                    UiIntent::DispatchCore(Box::new(UiCommand::LoadOlderTranscriptPage {
                        thread_id: tid.to_owned(),
                        before_seq: 50,
                        limit: 10,
                    })),
                );
            }
            assert_eq!(sent.borrow().len(), 1);
            {
                let pc = ui.page_coordinator.borrow();
                assert_eq!(
                    pc.older_in_flight.as_ref().map(|r| r.thread_id.as_str()),
                    Some("thr-a")
                );
                assert_eq!(
                    pc.queued_older_transcript
                        .as_ref()
                        .map(|r| r.thread_id.as_str()),
                    Some("thr-b")
                );
                assert_eq!(pc.extra_queued_older_transcript.len(), 1);
                assert_eq!(pc.extra_queued_older_transcript[0].thread_id, "thr-c");
                assert!(pc.is_page_active_for(
                    PageConsumer::Transcript,
                    None,
                    "thr-c",
                    PageDirection::Older,
                    50
                ));
            }

            // A returns valid older page 40..=49 -> MUST NOT be dropped despite current_gen == 3!
            let mut drv = PumpDriver::new();
            let out_a = drv.process_frames(
                &ui,
                vec![SubscriberFrame::Event(SequencedEvent {
                    seq: 1,
                    event: CoreEvent::OlderTranscriptPageLoaded(TranscriptPage {
                        thread_id: "thr-a".to_owned(),
                        items: make_seq_items("thr-a", 40..=49),
                        total_items: 100,
                        earliest_seq: Some(40),
                        latest_seq: Some(49),
                        has_more: true,
                        has_newer: false,
                        payload_blobs: Vec::new(),
                    }),
                })],
                1,
            );
            assert_eq!(
                ui.model
                    .borrow()
                    .threads
                    .iter()
                    .find(|t| t.id == "thr-a")
                    .and_then(|t| t.earliest_loaded_seq),
                Some(40),
                "thread A page MUST land instead of being invalidated by B/C generations"
            );
            assert_eq!(notices.borrow().len(), 1);
            assert_eq!(notices.borrow()[0].thread_id, "thr-a");
            assert!(matches!(
                notices.borrow()[0].outcome,
                PageOutcomeKind::Landed {
                    items_count: 10,
                    applied_count: 10,
                    has_more: true,
                    earliest_seq: Some(40),
                    latest_seq: Some(49),
                }
            ));
            // B promoted automatically, C shifted into head slot!
            assert_eq!(out_a.commands.len(), 1);
            assert!(matches!(
                &out_a.commands[0],
                UiCommand::LoadOlderTranscriptPage { thread_id, before_seq: 50, .. }
                if thread_id == "thr-b"
            ));
            let meta_b = out_a.command_read_metas[0].clone().expect("meta B");
            assert!(dispatch_tracked_read_command(&ui, out_a.commands[0].clone(), meta_b).is_ok());
            assert_eq!(
                ui.page_coordinator
                    .borrow()
                    .queued_older_transcript
                    .as_ref()
                    .map(|r| r.thread_id.as_str()),
                Some("thr-c")
            );

            // B returns -> lands and promotes C.
            let out_b = drv.process_frames(
                &ui,
                vec![SubscriberFrame::Event(SequencedEvent {
                    seq: 2,
                    event: CoreEvent::OlderTranscriptPageLoaded(TranscriptPage {
                        thread_id: "thr-b".to_owned(),
                        items: make_seq_items("thr-b", 40..=49),
                        total_items: 100,
                        earliest_seq: Some(40),
                        latest_seq: Some(49),
                        has_more: true,
                        has_newer: false,
                        payload_blobs: Vec::new(),
                    }),
                })],
                2,
            );
            assert_eq!(notices.borrow().len(), 2);
            assert_eq!(notices.borrow()[1].thread_id, "thr-b");
            assert!(matches!(
                notices.borrow()[1].outcome,
                PageOutcomeKind::Landed {
                    applied_count: 10,
                    ..
                }
            ));
            assert_eq!(out_b.commands.len(), 1);
            let meta_c = out_b.command_read_metas[0].clone().expect("meta C");
            assert!(dispatch_tracked_read_command(&ui, out_b.commands[0].clone(), meta_c).is_ok());

            // C returns -> lands cleanly.
            let _ = drv.process_frames(
                &ui,
                vec![SubscriberFrame::Event(SequencedEvent {
                    seq: 3,
                    event: CoreEvent::OlderTranscriptPageLoaded(TranscriptPage {
                        thread_id: "thr-c".to_owned(),
                        items: make_seq_items("thr-c", 40..=49),
                        total_items: 100,
                        earliest_seq: Some(40),
                        latest_seq: Some(49),
                        has_more: false,
                        has_newer: false,
                        payload_blobs: Vec::new(),
                    }),
                })],
                3,
            );
            assert_eq!(notices.borrow().len(), 3);
            assert_eq!(notices.borrow()[2].thread_id, "thr-c");
            assert!(matches!(
                notices.borrow()[2].outcome,
                PageOutcomeKind::Landed {
                    applied_count: 10,
                    has_more: false,
                    ..
                }
            ));
        });
        owner.dispose();
    }

    #[test]
    fn b01_error_attribution_targets_exact_in_flight_thread_and_consumer() {
        let _prefs_guard = LocalPrefsTestGuard::acquire();
        let rt = Runtime::default();
        let _entered = rt.enter();
        let (owner, ()) = create_root(|| {
            let mut model = WorkbenchStore::empty_state();
            model
                .threads
                .push(make_local_thread_with_window("thr-a", 50, 59));
            model
                .threads
                .push(make_local_thread_with_window("thr-b", 50, 59));
            let ui = make_ui(model);
            *ui.command_sink.borrow_mut() = Some(Rc::new(|_| Ok(SendDisposition::Queued)));

            let notices = Rc::new(RefCell::new(Vec::<PageOutcomeNotice>::new()));
            let n_c = Rc::clone(&notices);
            ui.page_outcomes.subscribe(move |_, notice| {
                n_c.borrow_mut().push(notice.clone());
            });

            // A in-flight, B queued -> bare local error MUST attribute strictly to A and advance B!
            handle_intent(
                &ui,
                UiIntent::LoadOlderTranscript {
                    consumer: PageConsumer::Transcript,
                    thread_id: "thr-a".to_owned(),
                    before_seq: 50,
                    limit: 10,
                },
            );
            handle_intent(
                &ui,
                UiIntent::LoadOlderTranscript {
                    consumer: PageConsumer::Transcript,
                    thread_id: "thr-b".to_owned(),
                    before_seq: 50,
                    limit: 10,
                },
            );

            let mut drv = PumpDriver::new();
            let out = drv.process_frames(
                &ui,
                vec![SubscriberFrame::Event(SequencedEvent {
                    seq: 1,
                    event: CoreEvent::Error {
                        operation: "LoadOlderTranscriptPage".to_owned(),
                        message: "sqlite read failed".to_owned(),
                    },
                })],
                1,
            );
            assert_eq!(notices.borrow().len(), 1);
            assert_eq!(notices.borrow()[0].consumer, PageConsumer::Transcript);
            assert_eq!(notices.borrow()[0].thread_id, "thr-a");
            assert!(matches!(
                &notices.borrow()[0].outcome,
                PageOutcomeKind::Failed { reason } if reason == "sqlite read failed"
            ));
            assert_eq!(out.commands.len(), 1);
            assert!(matches!(
                &out.commands[0],
                UiCommand::LoadOlderTranscriptPage { thread_id, .. } if thread_id == "thr-b"
            ));

            // Clear B, then issue LibraryInspector page and fail it -> consumer must be LibraryInspector!
            ui.page_coordinator.borrow_mut().older_pending_dispatch = None;
            handle_intent(
                &ui,
                UiIntent::LoadOlderTranscript {
                    consumer: PageConsumer::LibraryInspector,
                    thread_id: "thr-a".to_owned(),
                    before_seq: 50,
                    limit: 10,
                },
            );
            let _ = drv.process_frames(
                &ui,
                vec![SubscriberFrame::Event(SequencedEvent {
                    seq: 2,
                    event: CoreEvent::Error {
                        operation: "LoadOlderTranscriptPage".to_owned(),
                        message: "inspector io err".to_owned(),
                    },
                })],
                2,
            );
            assert_eq!(notices.borrow().len(), 2);
            assert_eq!(notices.borrow()[1].consumer, PageConsumer::LibraryInspector);
            assert_eq!(notices.borrow()[1].thread_id, "thr-a");
            assert!(matches!(
                &notices.borrow()[1].outcome,
                PageOutcomeKind::Failed { reason } if reason == "inspector io err"
            ));
        });
        owner.dispose();
    }

    #[test]
    fn b01_remote_page_deduplication_landed_and_error_outcomes() {
        let _prefs_guard = LocalPrefsTestGuard::acquire();
        let rt = Runtime::default();
        let _entered = rt.enter();
        let (owner, ()) = create_root(|| {
            let mut model = WorkbenchStore::empty_state();
            let remote_summary = RemoteThreadSummary {
                host_id: "peer-1".to_owned(),
                shared_workspace_id: "sw-1".to_owned(),
                thread_id: "thr-r".to_owned(),
                title: "远端会话".to_owned(),
                harness: HarnessKind::Codex,
                model_id: None,
                thinking_level: None,
                state: ThreadRunState::Idle,
                updated_label: "刚刚".to_owned(),
                updated_at_ms: 1,
                total_transcript_items: 100,
                parent_thread_id: None,
                delegation_request_id: None,
                delegation_phase: None,
                pending_interaction_count: 0,
            };
            let initial_page = TranscriptPage {
                thread_id: "thr-r".to_owned(),
                items: make_seq_items("rem", 50..=59),
                total_items: 100,
                earliest_seq: Some(50),
                latest_seq: Some(59),
                has_more: true,
                has_newer: false,
                payload_blobs: Vec::new(),
            };
            model.active_remote_thread = Some(ActiveRemoteThreadState::from_opened(
                "peer-1".to_owned(),
                "Peer 1".to_owned(),
                remote_summary,
                initial_page,
                1,
            ));

            let ui = make_ui(model);
            let sent = Rc::new(RefCell::new(Vec::<UiCommand>::new()));
            let s_c = Rc::clone(&sent);
            *ui.command_sink.borrow_mut() = Some(Rc::new(move |cmd| {
                s_c.borrow_mut().push(cmd);
                Ok(SendDisposition::Queued)
            }));
            let notices = Rc::new(RefCell::new(Vec::<PageOutcomeNotice>::new()));
            let n_c = Rc::clone(&notices);
            ui.page_outcomes.subscribe(move |_, notice| {
                n_c.borrow_mut().push(notice.clone());
            });

            // Two concurrent remote requests for the SAME cursor deduplicate to 1 send!
            for _ in 0..2 {
                handle_intent(
                    &ui,
                    UiIntent::DispatchCore(Box::new(UiCommand::LoadRemoteTranscriptPage {
                        host_id: "peer-1".to_owned(),
                        shared_workspace_id: Some("sw-1".to_owned()),
                        thread_id: "thr-r".to_owned(),
                        before_seq: Some(50),
                        after_seq: None,
                        limit: 10,
                    })),
                );
            }
            assert_eq!(sent.borrow().len(), 1);
            assert!(ui.page_coordinator.borrow().is_page_active_for(
                PageConsumer::Transcript,
                Some("peer-1"),
                "thr-r",
                PageDirection::Older,
                50,
            ));

            let mut drv = PumpDriver::new();
            let _ = drv.process_frames(
                &ui,
                vec![SubscriberFrame::Event(SequencedEvent {
                    seq: 1,
                    event: CoreEvent::RemoteThreadResynced {
                        host_id: "peer-1".to_owned(),
                        thread_id: "thr-r".to_owned(),
                        items: make_seq_items("rem", 40..=49),
                        latest_seq: Some(59),
                        thread: None,
                        pending_interactions: Vec::new(),
                        reason: RemoteResyncReason::OlderHistoryPage { has_more: true },
                    },
                })],
                1,
            );
            assert_eq!(notices.borrow().len(), 1);
            assert_eq!(notices.borrow()[0].host_id.as_deref(), Some("peer-1"));
            assert_eq!(
                notices.borrow()[0].shared_workspace_id.as_deref(),
                Some("sw-1")
            );
            assert!(matches!(
                notices.borrow()[0].outcome,
                PageOutcomeKind::Landed {
                    items_count: 10,
                    has_more: true,
                    ..
                }
            ));

            // Next remote request fails via CoreEvent::Error -> emits exact Failed notice.
            handle_intent(
                &ui,
                UiIntent::DispatchCore(Box::new(UiCommand::LoadRemoteTranscriptPage {
                    host_id: "peer-1".to_owned(),
                    shared_workspace_id: Some("sw-1".to_owned()),
                    thread_id: "thr-r".to_owned(),
                    before_seq: Some(40),
                    after_seq: None,
                    limit: 10,
                })),
            );
            let _ = drv.process_frames(
                &ui,
                vec![SubscriberFrame::Event(SequencedEvent {
                    seq: 2,
                    event: CoreEvent::Error {
                        operation: "LoadRemoteTranscriptPage(peer-1/thr-r)".to_owned(),
                        message: "peer offline".to_owned(),
                    },
                })],
                2,
            );
            assert_eq!(notices.borrow().len(), 2);
            assert_eq!(notices.borrow()[1].host_id.as_deref(), Some("peer-1"));
            assert!(matches!(
                &notices.borrow()[1].outcome,
                PageOutcomeKind::Failed { reason } if reason == "peer offline"
            ));
        });
        owner.dispose();
    }

    #[test]
    fn b02_sync_disconnect_exhaustion_async_disconnect_channel_close_and_lagged_emit_failed() {
        let _prefs_guard = LocalPrefsTestGuard::acquire();
        let rt = Runtime::default();
        let _entered = rt.enter();
        let (owner, ()) = create_root(|| {
            let notices = Rc::new(RefCell::new(Vec::<PageOutcomeNotice>::new()));

            // (a) Sync no-transport disconnect emits exactly 1 Failed outcome.
            {
                let ui = make_ui(WorkbenchStore::empty_state());
                let n_c = Rc::clone(&notices);
                ui.page_outcomes
                    .subscribe(move |_, notice| n_c.borrow_mut().push(notice.clone()));
                handle_intent(
                    &ui,
                    UiIntent::LoadOlderTranscript {
                        consumer: PageConsumer::Transcript,
                        thread_id: "thr-sync-dc".to_owned(),
                        before_seq: 20,
                        limit: 10,
                    },
                );
                assert_eq!(notices.borrow().len(), 1);
                assert_eq!(notices.borrow()[0].thread_id, "thr-sync-dc");
                assert!(matches!(
                    notices.borrow()[0].outcome,
                    PageOutcomeKind::Failed { .. }
                ));
            }

            // (b) Backpressure retries exhausted (5 attempts) emits exactly 1 Failed outcome.
            notices.borrow_mut().clear();
            {
                let ui = make_ui(WorkbenchStore::empty_state());
                *ui.command_sink.borrow_mut() = Some(Rc::new(|cmd| {
                    Err(CommandSendError::Backpressure {
                        command: Box::new(cmd),
                        capacity: 1,
                    })
                }));
                let n_c = Rc::clone(&notices);
                ui.page_outcomes
                    .subscribe(move |_, notice| n_c.borrow_mut().push(notice.clone()));
                handle_intent(
                    &ui,
                    UiIntent::LoadOlderTranscript {
                        consumer: PageConsumer::Transcript,
                        thread_id: "thr-bp-ex".to_owned(),
                        before_seq: 30,
                        limit: 10,
                    },
                );
                assert!(notices.borrow().is_empty());
                for _ in 0..=MAX_IDEMPOTENT_BACKPRESSURE_RETRIES {
                    let _ = retry_backpressured_commands(&ui);
                }
                assert_eq!(notices.borrow().len(), 1);
                assert_eq!(notices.borrow()[0].thread_id, "thr-bp-ex");
                assert!(matches!(
                    notices.borrow()[0].outcome,
                    PageOutcomeKind::Failed { .. }
                ));
            }

            // (c) Async disconnect during backpressure retry emits exactly 1 Failed outcome.
            notices.borrow_mut().clear();
            {
                let ui = make_ui(WorkbenchStore::empty_state());
                let mode = Rc::new(Cell::new(0u8));
                let m_c = Rc::clone(&mode);
                *ui.command_sink.borrow_mut() = Some(Rc::new(move |cmd| {
                    if m_c.get() == 0 {
                        Err(CommandSendError::Backpressure {
                            command: Box::new(cmd),
                            capacity: 1,
                        })
                    } else {
                        Err(CommandSendError::Disconnected)
                    }
                }));
                let n_c = Rc::clone(&notices);
                ui.page_outcomes
                    .subscribe(move |_, notice| n_c.borrow_mut().push(notice.clone()));
                handle_intent(
                    &ui,
                    UiIntent::LoadOlderTranscript {
                        consumer: PageConsumer::Transcript,
                        thread_id: "thr-async-dc".to_owned(),
                        before_seq: 40,
                        limit: 10,
                    },
                );
                mode.set(1);
                let _ = retry_backpressured_commands(&ui);
                assert_eq!(notices.borrow().len(), 1);
                assert_eq!(notices.borrow()[0].thread_id, "thr-async-dc");
                assert!(matches!(
                    notices.borrow()[0].outcome,
                    PageOutcomeKind::Failed { .. }
                ));
            }

            // (d) Event channel closed fails both local and remote in-flight pages.
            notices.borrow_mut().clear();
            {
                let ui = make_ui(WorkbenchStore::empty_state());
                *ui.command_sink.borrow_mut() = Some(Rc::new(|_| Ok(SendDisposition::Queued)));
                let n_c = Rc::clone(&notices);
                ui.page_outcomes
                    .subscribe(move |_, notice| n_c.borrow_mut().push(notice.clone()));
                handle_intent(
                    &ui,
                    UiIntent::LoadOlderTranscript {
                        consumer: PageConsumer::Transcript,
                        thread_id: "thr-ch-local".to_owned(),
                        before_seq: 50,
                        limit: 10,
                    },
                );
                handle_intent(
                    &ui,
                    UiIntent::DispatchCore(Box::new(UiCommand::LoadRemoteTranscriptPage {
                        host_id: "peer-ch".to_owned(),
                        shared_workspace_id: Some("sw-ch".to_owned()),
                        thread_id: "thr-ch-rem".to_owned(),
                        before_seq: Some(60),
                        after_seq: None,
                        limit: 10,
                    })),
                );
                let mut drv = PumpDriver::new();
                drv.handle_event_channel_closed(&ui);
                assert_eq!(notices.borrow().len(), 2);
                assert!(
                    notices
                        .borrow()
                        .iter()
                        .all(|n| matches!(n.outcome, PageOutcomeKind::Failed { .. }))
                );
            }

            // (e) Lagged drops in-flight request with Failed outcome while keeping queued successor alive.
            notices.borrow_mut().clear();
            {
                let ui = make_ui(WorkbenchStore::empty_state());
                *ui.command_sink.borrow_mut() = Some(Rc::new(|_| Ok(SendDisposition::Queued)));
                let n_c = Rc::clone(&notices);
                ui.page_outcomes
                    .subscribe(move |_, notice| n_c.borrow_mut().push(notice.clone()));
                handle_intent(
                    &ui,
                    UiIntent::LoadOlderTranscript {
                        consumer: PageConsumer::Transcript,
                        thread_id: "thr-lag-a".to_owned(),
                        before_seq: 50,
                        limit: 10,
                    },
                );
                handle_intent(
                    &ui,
                    UiIntent::LoadOlderTranscript {
                        consumer: PageConsumer::Transcript,
                        thread_id: "thr-lag-b".to_owned(),
                        before_seq: 50,
                        limit: 10,
                    },
                );
                let mut drv = PumpDriver::new();
                let _ = drv.process_frames(
                    &ui,
                    vec![SubscriberFrame::Lagged { missed_from_seq: 1 }],
                    1,
                );
                assert_eq!(notices.borrow().len(), 1);
                assert_eq!(notices.borrow()[0].thread_id, "thr-lag-a");
                assert!(matches!(
                    notices.borrow()[0].outcome,
                    PageOutcomeKind::Failed { .. }
                ));
                assert_eq!(
                    ui.page_coordinator
                        .borrow()
                        .queued_older_transcript
                        .as_ref()
                        .map(|r| r.thread_id.as_str()),
                    Some("thr-lag-b"),
                    "queued successor B must remain queued until post-Lagged snapshot confirms"
                );
            }
        });
        owner.dispose();
    }

    #[test]
    fn n01_preflight_cancel_bus_notifies_on_remove_and_capacity_512_eviction() {
        let rt = Runtime::default();
        let _entered = rt.enter();
        let (owner, ()) = create_root(|| {
            let ui = make_ui(WorkbenchStore::empty_state());
            let cancelled_ids = Rc::new(RefCell::new(Vec::<u64>::new()));
            let c_c = Rc::clone(&cancelled_ids);
            ui.preflight_cancelled.subscribe(move |_, req_id| {
                c_c.borrow_mut().push(req_id);
            });

            for id in 1..=512u64 {
                ui.register_preflight_context(PreflightRequestContext {
                    request_id: id,
                    draft_key: format!("dk-{id}"),
                    draft_version: 1,
                    queue_item_id: None,
                    annotations_fingerprint: String::new(),
                });
            }
            assert!(
                cancelled_ids.borrow().is_empty(),
                "up to 512 contexts must fit without eviction"
            );

            // 513th context evicts oldest (1) and broadcasts cancellation on PreflightCancelBus!
            ui.register_preflight_context(PreflightRequestContext {
                request_id: 513,
                draft_key: "dk-513".to_owned(),
                draft_version: 1,
                queue_item_id: None,
                annotations_fingerprint: String::new(),
            });
            assert_eq!(*cancelled_ids.borrow(), vec![1]);
            assert!(ui.preflight_context(1).is_none());

            // Explicit removal broadcasts cancellation too!
            assert!(ui.remove_preflight_context(2).is_some());
            assert_eq!(*cancelled_ids.borrow(), vec![1, 2]);
            // Removing absent ID is a no-op.
            assert!(ui.remove_preflight_context(2).is_none());
            assert_eq!(*cancelled_ids.borrow(), vec![1, 2]);
        });
        owner.dispose();
    }

    #[test]
    fn p1_1_remote_page_backpressure_then_lagged_fails_cleanly_and_allows_retry_same_cursor() {
        let _prefs_guard = LocalPrefsTestGuard::acquire();
        use std::collections::BTreeMap;
        use workbench_core::model::{InitialStoreSnapshot, ThreadSearchPage};
        use workbench_core::peer::PairedPeerRecord;

        let rt = Runtime::default();
        let _entered = rt.enter();
        let (owner, ()) = create_root(|| {
            let mut model = WorkbenchStore::empty_state();
            let remote_summary = RemoteThreadSummary {
                host_id: "peer-p11".to_owned(),
                shared_workspace_id: "sw-p11".to_owned(),
                thread_id: "thr-p11".to_owned(),
                title: "远端分页 P1-1".to_owned(),
                harness: HarnessKind::Codex,
                model_id: None,
                thinking_level: None,
                state: ThreadRunState::Idle,
                updated_label: "刚刚".to_owned(),
                updated_at_ms: 1,
                total_transcript_items: 100,
                parent_thread_id: None,
                delegation_request_id: None,
                delegation_phase: None,
                pending_interaction_count: 0,
            };
            let initial_page = TranscriptPage {
                thread_id: "thr-p11".to_owned(),
                items: make_seq_items("p11", 50..=59),
                total_items: 100,
                earliest_seq: Some(50),
                latest_seq: Some(59),
                has_more: true,
                has_newer: false,
                payload_blobs: Vec::new(),
            };
            model.active_remote_thread = Some(ActiveRemoteThreadState::from_opened(
                "peer-p11".to_owned(),
                "Peer P11".to_owned(),
                remote_summary,
                initial_page,
                1,
            ));

            let ui = make_ui(model);
            // Mode: 1 = Backpressure, 0 = Ok(Queued)
            let mode = Rc::new(Cell::new(1u8));
            let sent = Rc::new(RefCell::new(Vec::<UiCommand>::new()));
            {
                let m_c = Rc::clone(&mode);
                let s_c = Rc::clone(&sent);
                *ui.command_sink.borrow_mut() = Some(Rc::new(move |cmd| {
                    if m_c.get() == 0 {
                        s_c.borrow_mut().push(cmd);
                        Ok(SendDisposition::Queued)
                    } else {
                        Err(CommandSendError::Backpressure {
                            command: Box::new(cmd),
                            capacity: 1,
                        })
                    }
                }));
            }

            let notices = Rc::new(RefCell::new(Vec::<PageOutcomeNotice>::new()));
            let n_c = Rc::clone(&notices);
            ui.page_outcomes
                .subscribe(move |_, notice| n_c.borrow_mut().push(notice.clone()));

            // 1. Remote page hits Backpressure -> queued in both `remote_pending_dispatch_pages`
            //    and `pending_backpressure`.
            handle_intent(
                &ui,
                UiIntent::DispatchCore(Box::new(UiCommand::LoadRemoteTranscriptPage {
                    host_id: "peer-p11".to_owned(),
                    shared_workspace_id: Some("sw-p11".to_owned()),
                    thread_id: "thr-p11".to_owned(),
                    before_seq: Some(50),
                    after_seq: None,
                    limit: 10,
                })),
            );
            assert_eq!(
                ui.page_coordinator
                    .borrow()
                    .remote_pending_dispatch_pages
                    .len(),
                1
            );
            assert_eq!(ui.pending_backpressure.borrow().len(), 1);
            assert!(notices.borrow().is_empty());

            // 2. Lagged arrives -> MUST drain `remote_pending_dispatch_pages` AND prune
            //    `pending_backpressure` AND emit strictly 1 Failed notice!
            let mut drv = PumpDriver::new();
            let lag_out =
                drv.process_frames(&ui, vec![SubscriberFrame::Lagged { missed_from_seq: 1 }], 1);
            assert_eq!(notices.borrow().len(), 1);
            assert_eq!(notices.borrow()[0].host_id.as_deref(), Some("peer-p11"));
            assert_eq!(notices.borrow()[0].thread_id, "thr-p11");
            assert_eq!(notices.borrow()[0].cursor_seq, 50);
            assert!(matches!(
                notices.borrow()[0].outcome,
                PageOutcomeKind::Failed { .. }
            ));
            assert!(
                ui.page_coordinator
                    .borrow()
                    .remote_pending_dispatch_pages
                    .is_empty(),
                "Lagged must drain remote_pending_dispatch_pages with zero orphan entries"
            );
            assert!(
                ui.pending_backpressure.borrow().is_empty(),
                "Lagged must prune LoadRemoteTranscriptPage from pending_backpressure"
            );
            assert!(!ui.page_coordinator.borrow().has_pending_work());

            // 3. Direct retry_backpressured_commands while still read-isolated must also atomically
            //    fail & drain any remote pending entry if present (defensive guard).
            {
                let mut pc = ui.page_coordinator.borrow_mut();
                pc.remote_pending_dispatch_pages.push_back((
                    crate::store::ActivePageRequest {
                        consumer: PageConsumer::Transcript,
                        host_id: Some("peer-p11".to_owned()),
                        thread_id: "thr-p11".to_owned(),
                        direction: PageDirection::Older,
                        cursor_seq: 45,
                        limit: 10,
                        until_seq: None,
                        generation: 99,
                    },
                    Some("sw-p11".to_owned()),
                ));
            }
            ui.pending_backpressure
                .borrow_mut()
                .push(crate::store::BackpressuredCommand::new(
                    UiCommand::LoadRemoteTranscriptPage {
                        host_id: "peer-p11".to_owned(),
                        shared_workspace_id: Some("sw-p11".to_owned()),
                        thread_id: "thr-p11".to_owned(),
                        before_seq: Some(45),
                        after_seq: None,
                        limit: 10,
                    },
                    true,
                ));
            assert_eq!(retry_backpressured_commands(&ui), 0);
            assert_eq!(notices.borrow().len(), 2);
            assert_eq!(notices.borrow()[1].cursor_seq, 45);
            assert!(matches!(
                notices.borrow()[1].outcome,
                PageOutcomeKind::Failed { .. }
            ));
            assert!(
                ui.page_coordinator
                    .borrow()
                    .remote_pending_dispatch_pages
                    .is_empty()
            );

            // 4. Lift Lagged fence via confirmed InitialStateLoaded, restore transport -> retrying
            //    the EXACT SAME cursor (before_seq = 50) MUST dispatch & Land cleanly!
            for rcmd in &lag_out.post_ack_commands {
                drv.recovery.record_command_accepted(&rcmd.meta());
            }
            let snap = InitialStoreSnapshot {
                projects: Vec::new(),
                threads_page: ThreadSearchPage {
                    query: String::new(),
                    inbox_only: false,
                    threads: Vec::new(),
                    results: Vec::new(),
                    total_matches: 0,
                    page: 0,
                    page_size: 20,
                    has_more: false,
                },
                drafts: BTreeMap::new(),
                draft_payloads: BTreeMap::new(),
                native_session_files: BTreeMap::new(),
                thread_worktrees: BTreeMap::new(),
                thread_forks: BTreeMap::new(),
                background_host_mode: false,
                long_session_policy: Default::default(),
                long_session_enabled_threads: Vec::new(),
                local_host_identity: None,
                paired_peers: vec![PairedPeerRecord {
                    host_id: "peer-p11".to_owned(),
                    display_name: "Peer P11".to_owned(),
                    cert_sha256: "fp".to_owned(),
                    endpoints: Vec::new(),
                    relay_url: None,
                    paired_at_ms: 1,
                    revoked: false,
                    updated_at_ms: 1,
                }],
                shared_workspaces: Vec::new(),
                peer_relay_url: None,
                mcp_bridge: Default::default(),
                agy_workspace_commands: BTreeMap::new(),
                slash_templates: Vec::new(),
                harness_defaults: BTreeMap::new(),
            };
            let _ = drv.process_frames(
                &ui,
                vec![SubscriberFrame::Event(SequencedEvent {
                    seq: 10,
                    event: CoreEvent::InitialStateLoaded(snap),
                })],
                2,
            );
            assert!(!ui.page_coordinator.borrow().is_read_isolated());

            mode.set(0);
            handle_intent(
                &ui,
                UiIntent::DispatchCore(Box::new(UiCommand::LoadRemoteTranscriptPage {
                    host_id: "peer-p11".to_owned(),
                    shared_workspace_id: Some("sw-p11".to_owned()),
                    thread_id: "thr-p11".to_owned(),
                    before_seq: Some(50),
                    after_seq: None,
                    limit: 10,
                })),
            );
            assert_eq!(
                sent.borrow()
                    .iter()
                    .filter(|c| matches!(
                        c,
                        UiCommand::LoadRemoteTranscriptPage {
                            before_seq: Some(50),
                            ..
                        }
                    ))
                    .count(),
                1,
                "same cursor retry after Lagged recovery must NOT be poisoned by is_exact_page_active"
            );

            let _ = drv.process_frames(
                &ui,
                vec![SubscriberFrame::Event(SequencedEvent {
                    seq: 11,
                    event: CoreEvent::RemoteThreadResynced {
                        host_id: "peer-p11".to_owned(),
                        thread_id: "thr-p11".to_owned(),
                        items: make_seq_items("p11", 40..=49),
                        latest_seq: Some(59),
                        thread: None,
                        pending_interactions: Vec::new(),
                        reason: RemoteResyncReason::OlderHistoryPage { has_more: true },
                    },
                })],
                3,
            );
            assert_eq!(notices.borrow().len(), 3);
            assert!(matches!(
                notices.borrow()[2].outcome,
                PageOutcomeKind::Landed {
                    items_count: 10,
                    has_more: true,
                    ..
                }
            ));
            assert!(!ui.page_coordinator.borrow().has_pending_work());
        });
        owner.dispose();
    }

    #[test]
    fn p2_1_p2_2_window_replace_satisfies_queued_b_emits_outcome_and_promotes_extra_queued_c() {
        let _prefs_guard = LocalPrefsTestGuard::acquire();
        let rt = Runtime::default();
        let _entered = rt.enter();
        let (owner, ()) = create_root(|| {
            let mut model = WorkbenchStore::empty_state();
            model
                .threads
                .push(make_local_thread_with_window("thr-a", 50, 59));
            model
                .threads
                .push(make_local_thread_with_window("thr-b", 50, 59));
            model
                .threads
                .push(make_local_thread_with_window("thr-c", 50, 59));
            model.active_thread_id = Some("thr-b".to_owned());

            let ui = make_ui(model);
            *ui.command_sink.borrow_mut() = Some(Rc::new(|_| Ok(SendDisposition::Queued)));

            let notices = Rc::new(RefCell::new(Vec::<PageOutcomeNotice>::new()));
            let n_c = Rc::clone(&notices);
            ui.page_outcomes
                .subscribe(move |_, notice| n_c.borrow_mut().push(notice.clone()));

            // A in-flight, B queued head with `until_seq = 35`, C in `extra_queued_older_transcript`.
            handle_intent(
                &ui,
                UiIntent::DispatchCore(Box::new(UiCommand::LoadOlderTranscriptPage {
                    thread_id: "thr-a".to_owned(),
                    before_seq: 50,
                    limit: 10,
                })),
            );
            handle_intent(
                &ui,
                UiIntent::DispatchCore(Box::new(UiCommand::LoadTranscriptUntilSeq {
                    thread_id: "thr-b".to_owned(),
                    target_seq: 35,
                    before_seq: 50,
                })),
            );
            handle_intent(
                &ui,
                UiIntent::DispatchCore(Box::new(UiCommand::LoadOlderTranscriptPage {
                    thread_id: "thr-c".to_owned(),
                    before_seq: 50,
                    limit: 10,
                })),
            );
            assert_eq!(
                ui.page_coordinator
                    .borrow()
                    .queued_older_transcript
                    .as_ref()
                    .map(|r| r.thread_id.as_str()),
                Some("thr-b")
            );
            assert_eq!(
                ui.page_coordinator
                    .borrow()
                    .extra_queued_older_transcript
                    .len(),
                1
            );

            // Thread B receives a fresh tail window `30..=59` that ALREADY satisfies `until_seq = 35`:
            // B MUST emit a terminal notice and C MUST immediately shift from `extra_queued` to head!
            let mut drv = PumpDriver::new();
            let _ = drv.process_frames(
                &ui,
                vec![SubscriberFrame::Event(SequencedEvent {
                    seq: 1,
                    event: CoreEvent::ThreadTailPageLoaded {
                        thread: make_local_thread_with_window("thr-b", 30, 59),
                        tail_page: TranscriptPage {
                            thread_id: "thr-b".to_owned(),
                            items: make_seq_items("thr-b", 30..=59),
                            total_items: 100,
                            earliest_seq: Some(30),
                            latest_seq: Some(59),
                            has_more: true,
                            has_newer: false,
                            payload_blobs: Vec::new(),
                        },
                    },
                })],
                1,
            );
            assert_eq!(notices.borrow().len(), 1);
            assert_eq!(notices.borrow()[0].thread_id, "thr-b");
            assert!(matches!(
                notices.borrow()[0].outcome,
                PageOutcomeKind::Failed { .. }
            ));
            assert_eq!(
                ui.page_coordinator
                    .borrow()
                    .queued_older_transcript
                    .as_ref()
                    .map(|r| r.thread_id.as_str()),
                Some("thr-c"),
                "extra_queued thread C must immediately promote to head slot when B is satisfied"
            );
            assert!(
                ui.page_coordinator
                    .borrow()
                    .extra_queued_older_transcript
                    .is_empty()
            );

            // A completes -> A lands AND promotes C!
            let out_a = drv.process_frames(
                &ui,
                vec![SubscriberFrame::Event(SequencedEvent {
                    seq: 2,
                    event: CoreEvent::OlderTranscriptPageLoaded(TranscriptPage {
                        thread_id: "thr-a".to_owned(),
                        items: make_seq_items("thr-a", 40..=49),
                        total_items: 100,
                        earliest_seq: Some(40),
                        latest_seq: Some(49),
                        has_more: true,
                        has_newer: false,
                        payload_blobs: Vec::new(),
                    }),
                })],
                2,
            );
            assert_eq!(notices.borrow().len(), 2);
            assert_eq!(notices.borrow()[1].thread_id, "thr-a");
            assert!(matches!(
                notices.borrow()[1].outcome,
                PageOutcomeKind::Landed {
                    applied_count: 10,
                    ..
                }
            ));
            assert_eq!(out_a.commands.len(), 1);
            assert!(matches!(
                &out_a.commands[0],
                UiCommand::LoadOlderTranscriptPage { thread_id, before_seq: 50, .. }
                if thread_id == "thr-c"
            ));
            let meta_c = out_a.command_read_metas[0].clone().expect("meta C");
            assert!(dispatch_tracked_read_command(&ui, out_a.commands[0].clone(), meta_c).is_ok());

            // C completes -> C receives its single Landed outcome and coordinator finishes clean!
            let _ = drv.process_frames(
                &ui,
                vec![SubscriberFrame::Event(SequencedEvent {
                    seq: 3,
                    event: CoreEvent::OlderTranscriptPageLoaded(TranscriptPage {
                        thread_id: "thr-c".to_owned(),
                        items: make_seq_items("thr-c", 40..=49),
                        total_items: 100,
                        earliest_seq: Some(40),
                        latest_seq: Some(49),
                        has_more: false,
                        has_newer: false,
                        payload_blobs: Vec::new(),
                    }),
                })],
                3,
            );
            assert_eq!(notices.borrow().len(), 3);
            assert_eq!(notices.borrow()[2].thread_id, "thr-c");
            assert!(matches!(
                notices.borrow()[2].outcome,
                PageOutcomeKind::Landed {
                    applied_count: 10,
                    has_more: false,
                    ..
                }
            ));
            assert!(!ui.page_coordinator.borrow().has_pending_work());
        });
        owner.dispose();
    }

    fn make_remote_summary_for_test(host_id: &str, sw_id: &str, tid: &str) -> RemoteThreadSummary {
        RemoteThreadSummary {
            host_id: host_id.to_owned(),
            shared_workspace_id: sw_id.to_owned(),
            thread_id: tid.to_owned(),
            title: format!("远端 {host_id}/{tid}"),
            harness: HarnessKind::Codex,
            model_id: None,
            thinking_level: None,
            state: ThreadRunState::Idle,
            updated_label: "刚刚".to_owned(),
            updated_at_ms: 1,
            total_transcript_items: 100,
            parent_thread_id: None,
            delegation_request_id: None,
            delegation_phase: None,
            pending_interaction_count: 0,
        }
    }

    #[test]
    fn c01_remote_page_view_switch_and_reopen_drains_and_retries_cleanly() {
        let _prefs_guard = LocalPrefsTestGuard::acquire();
        use workbench_core::peer::PairedPeerRecord;

        let rt = Runtime::default();
        let _entered = rt.enter();
        let (owner, ()) = create_root(|| {
            let mut model = WorkbenchStore::empty_state();
            model.paired_peers.push(PairedPeerRecord {
                host_id: "peer-c01".to_owned(),
                display_name: "Peer C01".to_owned(),
                cert_sha256: "fp".to_owned(),
                endpoints: Vec::new(),
                relay_url: None,
                paired_at_ms: 1,
                revoked: false,
                updated_at_ms: 1,
            });
            let sum_a = make_remote_summary_for_test("peer-c01", "sw-1", "thr-a");
            let page_a = TranscriptPage {
                thread_id: "thr-a".to_owned(),
                items: make_seq_items("ra", 50..=59),
                total_items: 100,
                earliest_seq: Some(50),
                latest_seq: Some(59),
                has_more: true,
                has_newer: false,
                payload_blobs: Vec::new(),
            };
            model.active_remote_thread = Some(ActiveRemoteThreadState::from_opened(
                "peer-c01".to_owned(),
                "Peer C01".to_owned(),
                sum_a.clone(),
                page_a.clone(),
                1,
            ));

            let ui = make_ui(model);
            let sent = Rc::new(RefCell::new(Vec::<UiCommand>::new()));
            let s_c = Rc::clone(&sent);
            *ui.command_sink.borrow_mut() = Some(Rc::new(move |cmd| {
                s_c.borrow_mut().push(cmd);
                Ok(SendDisposition::Queued)
            }));

            let notices = Rc::new(RefCell::new(Vec::<PageOutcomeNotice>::new()));
            let n_c = Rc::clone(&notices);
            ui.page_outcomes
                .subscribe(move |_, notice| n_c.borrow_mut().push(notice.clone()));

            // 1. Dispatch remote older page (before_seq=50) on peer-c01/thr-a -> accepted in-flight.
            handle_intent(
                &ui,
                UiIntent::DispatchCore(Box::new(UiCommand::LoadRemoteTranscriptPage {
                    host_id: "peer-c01".to_owned(),
                    shared_workspace_id: Some("sw-1".to_owned()),
                    thread_id: "thr-a".to_owned(),
                    before_seq: Some(50),
                    after_seq: None,
                    limit: 10,
                })),
            );
            assert_eq!(ui.page_coordinator.borrow().remote_in_flight_pages.len(), 1);
            assert_eq!(
                sent.borrow()
                    .iter()
                    .filter(|c| matches!(c, UiCommand::LoadRemoteTranscriptPage { .. }))
                    .count(),
                1
            );

            // 2. Switch to remote view peer-c01/thr-b; Core silently drops thr-a's late page
            //    without emitting ANY event. UI MUST immediately fail thr-a's old page once and
            //    clear remote_in_flight_pages + record abandoned count!
            handle_intent(
                &ui,
                UiIntent::SelectThread {
                    host_id: Some("peer-c01".to_owned()),
                    shared_workspace_id: Some("sw-1".to_owned()),
                    thread_id: "thr-b".to_owned(),
                    target_seq: None,
                },
            );
            assert_eq!(notices.borrow().len(), 1);
            assert_eq!(notices.borrow()[0].thread_id, "thr-a");
            assert!(matches!(
                notices.borrow()[0].outcome,
                PageOutcomeKind::Failed { .. }
            ));
            assert!(
                ui.page_coordinator
                    .borrow()
                    .remote_in_flight_pages
                    .is_empty()
            );
            assert_eq!(
                ui.page_coordinator
                    .borrow()
                    .abandoned_remote_count("peer-c01", "thr-a"),
                1
            );

            // 3. Reopen peer-c01/thr-a (same window 50..=59) and retry EXACT SAME cursor before_seq=50:
            //    MUST NOT be swallowed by deduplication, MUST dispatch a fresh command & Land cleanly!
            let mut drv = PumpDriver::new();
            handle_intent(
                &ui,
                UiIntent::SelectThread {
                    host_id: Some("peer-c01".to_owned()),
                    shared_workspace_id: Some("sw-1".to_owned()),
                    thread_id: "thr-a".to_owned(),
                    target_seq: None,
                },
            );
            let _ = drv.process_frames(
                &ui,
                vec![SubscriberFrame::Event(SequencedEvent {
                    seq: 1,
                    event: CoreEvent::RemoteThreadOpened {
                        host_id: "peer-c01".to_owned(),
                        thread: sum_a,
                        snapshot: page_a,
                        pending_interactions: Vec::new(),
                        subscription_id: 2,
                    },
                })],
                1,
            );
            handle_intent(
                &ui,
                UiIntent::DispatchCore(Box::new(UiCommand::LoadRemoteTranscriptPage {
                    host_id: "peer-c01".to_owned(),
                    shared_workspace_id: Some("sw-1".to_owned()),
                    thread_id: "thr-a".to_owned(),
                    before_seq: Some(50),
                    after_seq: None,
                    limit: 10,
                })),
            );
            assert_eq!(
                sent.borrow()
                    .iter()
                    .filter(|c| matches!(
                        c,
                        UiCommand::LoadRemoteTranscriptPage {
                            thread_id,
                            before_seq: Some(50),
                            ..
                        } if thread_id == "thr-a"
                    ))
                    .count(),
                2,
                "same-cursor retry after view switch & reopen MUST dispatch a fresh command"
            );

            let _ = drv.process_frames(
                &ui,
                vec![SubscriberFrame::Event(SequencedEvent {
                    seq: 2,
                    event: CoreEvent::RemoteThreadResynced {
                        host_id: "peer-c01".to_owned(),
                        thread_id: "thr-a".to_owned(),
                        items: make_seq_items("ra", 40..=49),
                        latest_seq: Some(59),
                        thread: None,
                        pending_interactions: Vec::new(),
                        reason: RemoteResyncReason::OlderHistoryPage { has_more: true },
                    },
                })],
                2,
            );
            assert_eq!(notices.borrow().len(), 2);
            assert!(matches!(
                notices.borrow()[1].outcome,
                PageOutcomeKind::Landed {
                    items_count: 10,
                    ..
                }
            ));
            assert!(!ui.page_coordinator.borrow().has_pending_work());
        });
        owner.dispose();
    }

    #[test]
    fn c01_remote_page_single_flight_and_late_error_reply_disambiguation() {
        let _prefs_guard = LocalPrefsTestGuard::acquire();
        let rt = Runtime::default();
        let _entered = rt.enter();
        let (owner, ()) = create_root(|| {
            let mut model = WorkbenchStore::empty_state();
            let sum = make_remote_summary_for_test("peer-d", "sw-d", "thr-d");
            let page = TranscriptPage {
                thread_id: "thr-d".to_owned(),
                items: make_seq_items("rd", 50..=59),
                total_items: 100,
                earliest_seq: Some(50),
                latest_seq: Some(59),
                has_more: true,
                has_newer: true,
                payload_blobs: Vec::new(),
            };
            model.active_remote_thread = Some(ActiveRemoteThreadState::from_opened(
                "peer-d".to_owned(),
                "Peer D".to_owned(),
                sum,
                page,
                1,
            ));

            let ui = make_ui(model);
            let mode = Rc::new(Cell::new(0u8)); // 0 = Ok, 1 = Backpressure
            let sent = Rc::new(RefCell::new(Vec::<UiCommand>::new()));
            {
                let m_c = Rc::clone(&mode);
                let s_c = Rc::clone(&sent);
                *ui.command_sink.borrow_mut() = Some(Rc::new(move |cmd| {
                    if m_c.get() == 0 {
                        s_c.borrow_mut().push(cmd);
                        Ok(SendDisposition::Queued)
                    } else {
                        Err(CommandSendError::Backpressure {
                            command: Box::new(cmd),
                            capacity: 1,
                        })
                    }
                }));
            }

            let notices = Rc::new(RefCell::new(Vec::<PageOutcomeNotice>::new()));
            let n_c = Rc::clone(&notices);
            ui.page_outcomes
                .subscribe(move |_, notice| n_c.borrow_mut().push(notice.clone()));

            // (a) Single-flight serialization per (host_id, thread_id): 2nd distinct cursor queues.
            handle_intent(
                &ui,
                UiIntent::DispatchCore(Box::new(UiCommand::LoadRemoteTranscriptPage {
                    host_id: "peer-d".to_owned(),
                    shared_workspace_id: Some("sw-d".to_owned()),
                    thread_id: "thr-d".to_owned(),
                    before_seq: Some(50),
                    after_seq: None,
                    limit: 10,
                })),
            );
            handle_intent(
                &ui,
                UiIntent::DispatchCore(Box::new(UiCommand::LoadRemoteTranscriptPage {
                    host_id: "peer-d".to_owned(),
                    shared_workspace_id: Some("sw-d".to_owned()),
                    thread_id: "thr-d".to_owned(),
                    before_seq: Some(40),
                    after_seq: None,
                    limit: 10,
                })),
            );
            assert_eq!(sent.borrow().len(), 1);
            assert_eq!(ui.page_coordinator.borrow().remote_in_flight_pages.len(), 1);
            assert_eq!(ui.page_coordinator.borrow().remote_queued_pages.len(), 1);

            let mut drv = PumpDriver::new();
            let out_1 = drv.process_frames(
                &ui,
                vec![SubscriberFrame::Event(SequencedEvent {
                    seq: 1,
                    event: CoreEvent::RemoteThreadResynced {
                        host_id: "peer-d".to_owned(),
                        thread_id: "thr-d".to_owned(),
                        items: make_seq_items("rd", 40..=49),
                        latest_seq: Some(59),
                        thread: None,
                        pending_interactions: Vec::new(),
                        reason: RemoteResyncReason::OlderHistoryPage { has_more: true },
                    },
                })],
                1,
            );
            assert_eq!(notices.borrow().len(), 1);
            assert!(matches!(
                notices.borrow()[0].outcome,
                PageOutcomeKind::Landed { .. }
            ));
            assert_eq!(out_1.commands.len(), 1);
            assert!(dispatch_core_command(&ui, out_1.commands[0].clone()).is_ok());
            assert_eq!(ui.page_coordinator.borrow().remote_in_flight_pages.len(), 1);
            assert!(ui.page_coordinator.borrow().remote_queued_pages.is_empty());

            // Close view to abandon the in-flight before_seq=40 request (abandoned count = 1).
            handle_intent(
                &ui,
                UiIntent::DispatchCore(Box::new(UiCommand::CloseRemoteThread)),
            );
            assert_eq!(notices.borrow().len(), 2);
            assert_eq!(
                ui.page_coordinator
                    .borrow()
                    .abandoned_remote_count("peer-d", "thr-d"),
                1
            );

            // (b) New request hits Backpressure (stays in remote_pending_dispatch_pages).
            //     A late CoreEvent::Error from the abandoned task MUST consume abandoned count
            //     and NEVER kill the unaccepted pending_dispatch request!
            mode.set(1);
            handle_intent(
                &ui,
                UiIntent::DispatchCore(Box::new(UiCommand::LoadRemoteTranscriptPage {
                    host_id: "peer-d".to_owned(),
                    shared_workspace_id: Some("sw-d".to_owned()),
                    thread_id: "thr-d".to_owned(),
                    before_seq: Some(40),
                    after_seq: None,
                    limit: 10,
                })),
            );
            assert_eq!(
                ui.page_coordinator
                    .borrow()
                    .remote_pending_dispatch_pages
                    .len(),
                1
            );
            let _ = drv.process_frames(
                &ui,
                vec![SubscriberFrame::Event(SequencedEvent {
                    seq: 2,
                    event: CoreEvent::Error {
                        operation: "LoadRemoteTranscriptPage(peer-d/thr-d)".to_owned(),
                        message: "late abandoned err".to_owned(),
                    },
                })],
                2,
            );
            assert_eq!(
                notices.borrow().len(),
                2,
                "late error must NOT fail unaccepted remote_pending_dispatch_pages entry"
            );
            assert_eq!(
                ui.page_coordinator
                    .borrow()
                    .remote_pending_dispatch_pages
                    .len(),
                1
            );
            assert_eq!(
                ui.page_coordinator
                    .borrow()
                    .abandoned_remote_count("peer-d", "thr-d"),
                0
            );

            // (c) Promote pending request into in-flight and simulate 2 abandoned old tasks:
            //     - Wrong-direction NewerHistoryPage absorbed without popping Older request;
            //     - Late Error triggers 1 idempotent confirmation read without failing P_new;
            //     - Real OlderHistoryPage (< 40) lands P_new cleanly; duplicate reply is silent!
            mode.set(0);
            assert_eq!(retry_backpressured_commands(&ui), 1);
            assert_eq!(ui.page_coordinator.borrow().remote_in_flight_pages.len(), 1);
            {
                let mut pc = ui.page_coordinator.borrow_mut();
                pc.note_abandoned_remote_in_flight("peer-d".to_owned(), "thr-d".to_owned());
                pc.note_abandoned_remote_in_flight("peer-d".to_owned(), "thr-d".to_owned());
            }
            let _ = drv.process_frames(
                &ui,
                vec![SubscriberFrame::Event(SequencedEvent {
                    seq: 3,
                    event: CoreEvent::RemoteThreadResynced {
                        host_id: "peer-d".to_owned(),
                        thread_id: "thr-d".to_owned(),
                        items: make_seq_items("rd", 60..=65),
                        latest_seq: Some(65),
                        thread: None,
                        pending_interactions: Vec::new(),
                        reason: RemoteResyncReason::NewerHistoryPage { has_more: false },
                    },
                })],
                3,
            );
            assert_eq!(
                notices.borrow().len(),
                2,
                "opposite-direction late reply must NOT pop Older in-flight request"
            );
            assert_eq!(ui.page_coordinator.borrow().remote_in_flight_pages.len(), 1);

            let out_err = drv.process_frames(
                &ui,
                vec![SubscriberFrame::Event(SequencedEvent {
                    seq: 4,
                    event: CoreEvent::Error {
                        operation: "LoadRemoteTranscriptPage(peer-d/thr-d)".to_owned(),
                        message: "ambiguous late err".to_owned(),
                    },
                })],
                4,
            );
            assert_eq!(
                notices.borrow().len(),
                2,
                "first ambiguous error with abandoned>0 must emit 1 confirmation read, not fail P_new"
            );
            assert_eq!(out_err.commands.len(), 1);
            assert!(matches!(
                out_err.commands[0],
                UiCommand::LoadRemoteTranscriptPage {
                    before_seq: Some(40),
                    ..
                }
            ));
            assert!(dispatch_core_command(&ui, out_err.commands[0].clone()).is_ok());

            let _ = drv.process_frames(
                &ui,
                vec![
                    SubscriberFrame::Event(SequencedEvent {
                        seq: 5,
                        event: CoreEvent::RemoteThreadResynced {
                            host_id: "peer-d".to_owned(),
                            thread_id: "thr-d".to_owned(),
                            items: make_seq_items("rd", 30..=39),
                            latest_seq: Some(65),
                            thread: None,
                            pending_interactions: Vec::new(),
                            reason: RemoteResyncReason::OlderHistoryPage { has_more: true },
                        },
                    }),
                    // Duplicate idempotent confirmation reply arrives afterwards -> silent no-op!
                    SubscriberFrame::Event(SequencedEvent {
                        seq: 6,
                        event: CoreEvent::RemoteThreadResynced {
                            host_id: "peer-d".to_owned(),
                            thread_id: "thr-d".to_owned(),
                            items: make_seq_items("rd", 30..=39),
                            latest_seq: Some(65),
                            thread: None,
                            pending_interactions: Vec::new(),
                            reason: RemoteResyncReason::OlderHistoryPage { has_more: true },
                        },
                    }),
                ],
                5,
            );
            assert_eq!(notices.borrow().len(), 3);
            assert!(matches!(
                notices.borrow()[2].outcome,
                PageOutcomeKind::Landed { .. }
            ));
            assert!(!ui.page_coordinator.borrow().has_pending_work());

            // (d) True double-error (abandoned == 1, P_new itself also fails):
            //     1st error triggers confirmation read, 2nd error cleanly fails P_new!
            handle_intent(
                &ui,
                UiIntent::DispatchCore(Box::new(UiCommand::LoadRemoteTranscriptPage {
                    host_id: "peer-d".to_owned(),
                    shared_workspace_id: Some("sw-d".to_owned()),
                    thread_id: "thr-d".to_owned(),
                    before_seq: Some(30),
                    after_seq: None,
                    limit: 10,
                })),
            );
            ui.page_coordinator
                .borrow_mut()
                .note_abandoned_remote_in_flight("peer-d".to_owned(), "thr-d".to_owned());
            let out_e1 = drv.process_frames(
                &ui,
                vec![SubscriberFrame::Event(SequencedEvent {
                    seq: 7,
                    event: CoreEvent::Error {
                        operation: "LoadRemoteTranscriptPage(peer-d/thr-d)".to_owned(),
                        message: "real fail 1".to_owned(),
                    },
                })],
                7,
            );
            assert_eq!(out_e1.commands.len(), 1);
            assert_eq!(notices.borrow().len(), 3);
            let _ = drv.process_frames(
                &ui,
                vec![SubscriberFrame::Event(SequencedEvent {
                    seq: 8,
                    event: CoreEvent::Error {
                        operation: "LoadRemoteTranscriptPage(peer-d/thr-d)".to_owned(),
                        message: "real fail 2".to_owned(),
                    },
                })],
                8,
            );
            assert_eq!(notices.borrow().len(), 4);
            assert!(matches!(
                notices.borrow()[3].outcome,
                PageOutcomeKind::Failed { .. }
            ));
            assert!(!ui.page_coordinator.borrow().has_pending_work());
        });
        owner.dispose();
    }

    #[test]
    fn c02_lagged_preserves_queued_inspector_generation_and_lands_exact_id() {
        let _prefs_guard = LocalPrefsTestGuard::acquire();
        use std::collections::BTreeMap;
        use workbench_core::model::{InitialStoreSnapshot, ThreadSearchPage};

        let rt = Runtime::default();
        let _entered = rt.enter();
        let (owner, ()) = create_root(|| {
            let mut model = WorkbenchStore::empty_state();
            model
                .threads
                .push(make_local_thread_with_window("thr-insp-a", 50, 59));
            model
                .threads
                .push(make_local_thread_with_window("thr-insp-b", 50, 59));

            let ui = make_ui(model);
            *ui.command_sink.borrow_mut() = Some(Rc::new(|_| Ok(SendDisposition::Queued)));
            let notices = Rc::new(RefCell::new(Vec::<PageOutcomeNotice>::new()));
            let n_c = Rc::clone(&notices);
            ui.page_outcomes
                .subscribe(move |_, notice| n_c.borrow_mut().push(notice.clone()));

            // LibraryInspector A in-flight (gen = 1), B queued (gen = 2).
            handle_intent(
                &ui,
                UiIntent::LoadOlderTranscript {
                    consumer: PageConsumer::LibraryInspector,
                    thread_id: "thr-insp-a".to_owned(),
                    before_seq: 50,
                    limit: 50,
                },
            );
            let gen_a = ui
                .page_coordinator
                .borrow()
                .older_in_flight
                .as_ref()
                .expect("A in flight")
                .generation;
            handle_intent(
                &ui,
                UiIntent::LoadOlderTranscript {
                    consumer: PageConsumer::LibraryInspector,
                    thread_id: "thr-insp-b".to_owned(),
                    before_seq: 50,
                    limit: 50,
                },
            );
            let gen_b = ui
                .page_coordinator
                .borrow()
                .queued_older_inspector
                .as_ref()
                .expect("B queued")
                .generation;
            assert_eq!(gen_a, 1);
            assert_eq!(gen_b, 2);

            // Lagged drops A (gen 1) and MUST preserve B's original birth generation == 2!
            let mut drv = PumpDriver::new();
            let lag_out =
                drv.process_frames(&ui, vec![SubscriberFrame::Lagged { missed_from_seq: 1 }], 1);
            assert_eq!(notices.borrow().len(), 1);
            assert_eq!(notices.borrow()[0].generation, 1);
            assert!(matches!(
                notices.borrow()[0].outcome,
                PageOutcomeKind::Failed { .. }
            ));
            assert_eq!(
                ui.page_coordinator
                    .borrow()
                    .queued_older_inspector
                    .as_ref()
                    .expect("B remains queued")
                    .generation,
                2,
                "Lagged MUST NOT rewrite queued B's original generation"
            );

            // Confirmed InitialStateLoaded lifts fence and promotes B with original generation == 2.
            for rcmd in &lag_out.post_ack_commands {
                drv.recovery.record_command_accepted(&rcmd.meta());
            }
            let init_out = drv.process_frames(
                &ui,
                vec![SubscriberFrame::Event(SequencedEvent {
                    seq: 10,
                    event: CoreEvent::InitialStateLoaded(InitialStoreSnapshot {
                        projects: Vec::new(),
                        threads_page: ThreadSearchPage {
                            query: String::new(),
                            inbox_only: false,
                            threads: Vec::new(),
                            results: Vec::new(),
                            total_matches: 0,
                            page: 0,
                            page_size: 20,
                            has_more: false,
                        },
                        drafts: BTreeMap::new(),
                        draft_payloads: BTreeMap::new(),
                        native_session_files: BTreeMap::new(),
                        thread_worktrees: BTreeMap::new(),
                        thread_forks: BTreeMap::new(),
                        background_host_mode: false,
                        long_session_policy: Default::default(),
                        long_session_enabled_threads: Vec::new(),
                        local_host_identity: None,
                        paired_peers: Vec::new(),
                        shared_workspaces: Vec::new(),
                        peer_relay_url: None,
                        mcp_bridge: Default::default(),
                        agy_workspace_commands: BTreeMap::new(),
                        slash_templates: Vec::new(),
                        harness_defaults: BTreeMap::new(),
                    }),
                })],
                2,
            );
            assert_eq!(init_out.commands.len(), 1);
            let meta_b = init_out.command_read_metas[0].clone().expect("meta B");
            assert!(matches!(
                meta_b,
                ReadTrackMeta::Page {
                    consumer: PageConsumer::LibraryInspector,
                    direction: PageDirection::Older,
                    generation: 2,
                }
            ));
            assert!(
                dispatch_tracked_read_command(&ui, init_out.commands[0].clone(), meta_b).is_ok()
            );

            let _ = drv.process_frames(
                &ui,
                vec![SubscriberFrame::Event(SequencedEvent {
                    seq: 11,
                    event: CoreEvent::OlderTranscriptPageLoaded(TranscriptPage {
                        thread_id: "thr-insp-b".to_owned(),
                        items: make_seq_items("insp-b", 40..=49),
                        total_items: 100,
                        earliest_seq: Some(40),
                        latest_seq: Some(49),
                        has_more: true,
                        has_newer: false,
                        payload_blobs: Vec::new(),
                    }),
                })],
                3,
            );
            assert_eq!(notices.borrow().len(), 2);
            assert_eq!(notices.borrow()[1].thread_id, "thr-insp-b");
            assert_eq!(notices.borrow()[1].generation, 2);
            assert!(matches!(
                notices.borrow()[1].outcome,
                PageOutcomeKind::Landed {
                    items_count: 10,
                    ..
                }
            ));
        });
        owner.dispose();
    }

    #[test]
    fn c02_workspace_root_migration_blocks_cross_root_dedup_and_invalidates_old_root() {
        let _prefs_guard = LocalPrefsTestGuard::acquire();
        use workbench_core::model::{ThreadWorktreeInfo, WorkspaceProject};

        let rt = Runtime::default();
        let _entered = rt.enter();
        let (owner, ()) = create_root(|| {
            let mut model = WorkbenchStore::empty_state();
            model
                .workspaces
                .push(WorkspaceProject::from_local_path("ws-1", "/repo/root-1"));
            model
                .threads
                .push(make_local_thread_with_window("thr-mig", 50, 59));
            model.set_thread_worktree(
                "thr-mig",
                ThreadWorktreeInfo {
                    path: "/repo/root-1".to_owned(),
                    branch: "main".to_owned(),
                    base_ref: None,
                },
            );

            let ui = make_ui(model);
            let sent = Rc::new(RefCell::new(Vec::<UiCommand>::new()));
            let s_c = Rc::clone(&sent);
            *ui.command_sink.borrow_mut() = Some(Rc::new(move |cmd| {
                s_c.borrow_mut().push(cmd);
                Ok(SendDisposition::Queued)
            }));

            let notices = Rc::new(RefCell::new(Vec::<PageOutcomeNotice>::new()));
            let n_c = Rc::clone(&notices);
            ui.page_outcomes
                .subscribe(move |_, notice| n_c.borrow_mut().push(notice.clone()));

            // 1. Dispatch LibraryInspector before_seq=50 under root R1 -> in-flight (gen = 1).
            handle_intent(
                &ui,
                UiIntent::LoadOlderTranscript {
                    consumer: PageConsumer::LibraryInspector,
                    thread_id: "thr-mig".to_owned(),
                    before_seq: 50,
                    limit: 50,
                },
            );
            assert_eq!(sent.borrow().len(), 1);
            assert_eq!(
                ui.page_coordinator
                    .borrow()
                    .older_in_flight
                    .as_ref()
                    .expect("R1 in flight")
                    .generation,
                1
            );

            // 2. Migrate thread's authoritative worktree root R1 -> R2 and immediately request the
            //    EXACT SAME cursor before_seq=50! Must NOT deduplicate onto R1; R1 is invalidated
            //    and R2 is queued with fresh generation == 2!
            ui.model.borrow_mut().set_thread_worktree(
                "thr-mig",
                ThreadWorktreeInfo {
                    path: "/repo/root-2".to_owned(),
                    branch: "wt-2".to_owned(),
                    base_ref: None,
                },
            );
            handle_intent(
                &ui,
                UiIntent::LoadOlderTranscript {
                    consumer: PageConsumer::LibraryInspector,
                    thread_id: "thr-mig".to_owned(),
                    before_seq: 50,
                    limit: 50,
                },
            );
            assert_eq!(
                ui.page_coordinator
                    .borrow()
                    .queued_older_inspector
                    .as_ref()
                    .expect("R2 must queue instead of deduplicating onto R1")
                    .generation,
                2
            );
            assert!(
                !ui.page_coordinator.borrow().is_generation_valid(
                    PageConsumer::LibraryInspector,
                    PageDirection::Older,
                    1,
                ),
                "old root R1 generation 1 must be invalidated"
            );

            // 3. Old root R1 page arrives -> dropped as Failed(gen=1), NOT stored into
            //    library_inspector_page, and R2 (gen=2) is promoted immediately!
            let mut drv = PumpDriver::new();
            let out_r1 = drv.process_frames(
                &ui,
                vec![SubscriberFrame::Event(SequencedEvent {
                    seq: 1,
                    event: CoreEvent::OlderTranscriptPageLoaded(TranscriptPage {
                        thread_id: "thr-mig".to_owned(),
                        items: make_seq_items("r1-old", 40..=49),
                        total_items: 100,
                        earliest_seq: Some(40),
                        latest_seq: Some(49),
                        has_more: true,
                        has_newer: false,
                        payload_blobs: Vec::new(),
                    }),
                })],
                1,
            );
            assert!(
                ui.transient.borrow().library_inspector_page.is_none(),
                "invalidated R1 page MUST NOT pollute library_inspector_page"
            );
            assert_eq!(notices.borrow().len(), 1);
            assert_eq!(notices.borrow()[0].generation, 1);
            assert!(matches!(
                notices.borrow()[0].outcome,
                PageOutcomeKind::Failed { .. }
            ));
            assert_eq!(out_r1.commands.len(), 1);
            let meta_r2 = out_r1.command_read_metas[0].clone().expect("meta R2");
            assert!(
                dispatch_tracked_read_command(&ui, out_r1.commands[0].clone(), meta_r2).is_ok()
            );

            // 4. R2 page arrives -> lands cleanly with generation == 2!
            let _ = drv.process_frames(
                &ui,
                vec![SubscriberFrame::Event(SequencedEvent {
                    seq: 2,
                    event: CoreEvent::OlderTranscriptPageLoaded(TranscriptPage {
                        thread_id: "thr-mig".to_owned(),
                        items: make_seq_items("r2-fresh", 40..=49),
                        total_items: 100,
                        earliest_seq: Some(40),
                        latest_seq: Some(49),
                        has_more: false,
                        has_newer: false,
                        payload_blobs: Vec::new(),
                    }),
                })],
                2,
            );
            assert_eq!(notices.borrow().len(), 2);
            assert_eq!(notices.borrow()[1].generation, 2);
            assert!(matches!(
                notices.borrow()[1].outcome,
                PageOutcomeKind::Landed {
                    items_count: 10,
                    ..
                }
            ));
            assert!(ui.transient.borrow().library_inspector_page.is_some());
        });
        owner.dispose();
    }

    #[test]
    fn e02a_remote_confirmation_read_backpressure_exhaustion_emits_single_failed_and_unblocks_retry()
     {
        let _prefs_guard = LocalPrefsTestGuard::acquire();
        use std::cell::Cell;
        use workbench_core::model::ActiveRemoteThreadState;
        use workbench_core::peer::{RemoteResyncReason, RemoteThreadSummary};

        let rt = Runtime::default();
        let _entered = rt.enter();
        let (owner, ()) = create_root(|| {
            let mut model = WorkbenchStore::empty_state();
            let rem_summary = RemoteThreadSummary {
                host_id: "peer-e2a".to_owned(),
                shared_workspace_id: "sw-e2a".to_owned(),
                thread_id: "thr-e2a".to_owned(),
                title: "远端 E02a".to_owned(),
                harness: workbench_core::model::HarnessKind::Codex,
                model_id: None,
                thinking_level: None,
                state: workbench_core::model::ThreadRunState::Idle,
                updated_label: "刚刚".to_owned(),
                updated_at_ms: 1,
                total_transcript_items: 100,
                parent_thread_id: None,
                delegation_request_id: None,
                delegation_phase: None,
                pending_interaction_count: 0,
            };
            model.active_remote_thread = Some(ActiveRemoteThreadState::from_opened_with_pending(
                "peer-e2a".to_owned(),
                "Peer E2A".to_owned(),
                rem_summary,
                TranscriptPage {
                    thread_id: "thr-e2a".to_owned(),
                    items: make_seq_items("e2a", 50..=59),
                    total_items: 100,
                    earliest_seq: Some(50),
                    latest_seq: Some(59),
                    has_more: true,
                    has_newer: false,
                    payload_blobs: Vec::new(),
                },
                Vec::new(),
                1,
            ));

            let ui = make_ui(model);
            let bp_full = Rc::new(Cell::new(false));
            let sent_pages = Rc::new(Cell::new(0usize));
            {
                let bp_c = Rc::clone(&bp_full);
                let sp_c = Rc::clone(&sent_pages);
                *ui.command_sink.borrow_mut() = Some(Rc::new(move |cmd| {
                    if bp_c.get() {
                        Err(CommandSendError::Backpressure {
                            command: Box::new(cmd),
                            capacity: 1,
                        })
                    } else {
                        if matches!(cmd, UiCommand::LoadRemoteTranscriptPage { .. }) {
                            sp_c.set(sp_c.get() + 1);
                        }
                        Ok(SendDisposition::Queued)
                    }
                }));
            }
            let notices = Rc::new(RefCell::new(Vec::<PageOutcomeNotice>::new()));
            let n_c = Rc::clone(&notices);
            ui.page_outcomes
                .subscribe(move |_, notice| n_c.borrow_mut().push(notice.clone()));

            // 1. Old page abandoned silently after view switch (leaves abandoned = 1).
            ui.page_coordinator
                .borrow_mut()
                .note_abandoned_remote_in_flight("peer-e2a".to_owned(), "thr-e2a".to_owned());

            // 2. Request P(before=50) accepted into remote_in_flight_pages.
            handle_intent(
                &ui,
                UiIntent::DispatchCore(Box::new(UiCommand::LoadRemoteTranscriptPage {
                    host_id: "peer-e2a".to_owned(),
                    shared_workspace_id: Some("sw-e2a".to_owned()),
                    thread_id: "thr-e2a".to_owned(),
                    before_seq: Some(50),
                    after_seq: None,
                    limit: 10,
                })),
            );
            assert_eq!(sent_pages.get(), 1);
            assert_eq!(ui.page_coordinator.borrow().remote_in_flight_pages.len(), 1);

            // 3. Deliver P's real Error while abandoned == 1 -> moves P to pending_dispatch and
            //    emits confirmation read, which hits backpressure and exhausts all retries!
            let mut drv = PumpDriver::new();
            let out_err = drv.process_frames(
                &ui,
                vec![SubscriberFrame::Event(SequencedEvent {
                    seq: 1,
                    event: CoreEvent::Error {
                        operation: "LoadRemoteTranscriptPage(peer-e2a/thr-e2a)".to_owned(),
                        message: "real peer read failed".to_owned(),
                    },
                })],
                1,
            );
            assert!(ui.page_coordinator.borrow().last_page_event_isolated);
            assert_eq!(notices.borrow().len(), 0);
            assert_eq!(out_err.commands.len(), 1);
            assert_eq!(
                ui.page_coordinator
                    .borrow()
                    .remote_pending_dispatch_pages
                    .len(),
                1
            );

            bp_full.set(true);
            assert!(dispatch_core_command(&ui, out_err.commands[0].clone()).is_err());
            for _ in 0..=crate::bridge::dispatch::MAX_IDEMPOTENT_BACKPRESSURE_RETRIES {
                let _ = retry_backpressured_commands(&ui);
            }
            assert_eq!(
                notices.borrow().len(),
                1,
                "E02: backpressure exhaustion of confirmation read MUST emit exactly 1 Failed"
            );
            assert!(matches!(
                notices.borrow()[0].outcome,
                PageOutcomeKind::Failed { .. }
            ));
            assert!(
                !ui.page_coordinator.borrow().has_pending_work(),
                "E02: slot must be completely freed after confirmation read exhaustion"
            );

            // 4. Restore channel and retry exact same cursor before=50 -> MUST NOT be deduplicated!
            bp_full.set(false);
            let before_retry_sends = sent_pages.get();
            handle_intent(
                &ui,
                UiIntent::DispatchCore(Box::new(UiCommand::LoadRemoteTranscriptPage {
                    host_id: "peer-e2a".to_owned(),
                    shared_workspace_id: Some("sw-e2a".to_owned()),
                    thread_id: "thr-e2a".to_owned(),
                    before_seq: Some(50),
                    after_seq: None,
                    limit: 10,
                })),
            );
            assert_eq!(
                sent_pages.get(),
                before_retry_sends + 1,
                "E02: same-cursor retry after confirmation read exhaustion MUST dispatch"
            );
            let _ = drv.process_frames(
                &ui,
                vec![SubscriberFrame::Event(SequencedEvent {
                    seq: 2,
                    event: CoreEvent::RemoteThreadResynced {
                        host_id: "peer-e2a".to_owned(),
                        thread_id: "thr-e2a".to_owned(),
                        items: make_seq_items("e2a", 40..=49),
                        latest_seq: Some(59),
                        thread: None,
                        pending_interactions: Vec::new(),
                        reason: RemoteResyncReason::OlderHistoryPage { has_more: true },
                    },
                })],
                2,
            );
            assert_eq!(notices.borrow().len(), 2);
            assert!(matches!(
                notices.borrow()[1].outcome,
                PageOutcomeKind::Landed {
                    items_count: 10,
                    ..
                }
            ));
        });
        owner.dispose();
    }

    #[test]
    fn e02b_remote_duplicate_confirmation_reply_never_steals_queued_successor_p2() {
        let _prefs_guard = LocalPrefsTestGuard::acquire();
        use workbench_core::model::ActiveRemoteThreadState;
        use workbench_core::peer::{RemoteResyncReason, RemoteThreadSummary};

        let rt = Runtime::default();
        let _entered = rt.enter();
        let (owner, ()) = create_root(|| {
            let mut model = WorkbenchStore::empty_state();
            let rem_summary = RemoteThreadSummary {
                host_id: "peer-e2b".to_owned(),
                shared_workspace_id: "sw-e2b".to_owned(),
                thread_id: "thr-e2b".to_owned(),
                title: "远端 E02b".to_owned(),
                harness: workbench_core::model::HarnessKind::Codex,
                model_id: None,
                thinking_level: None,
                state: workbench_core::model::ThreadRunState::Idle,
                updated_label: "刚刚".to_owned(),
                updated_at_ms: 1,
                total_transcript_items: 100,
                parent_thread_id: None,
                delegation_request_id: None,
                delegation_phase: None,
                pending_interaction_count: 0,
            };
            model.active_remote_thread = Some(ActiveRemoteThreadState::from_opened_with_pending(
                "peer-e2b".to_owned(),
                "Peer E2B".to_owned(),
                rem_summary,
                TranscriptPage {
                    thread_id: "thr-e2b".to_owned(),
                    items: make_seq_items("e2b", 50..=59),
                    total_items: 100,
                    earliest_seq: Some(50),
                    latest_seq: Some(59),
                    has_more: true,
                    has_newer: false,
                    payload_blobs: Vec::new(),
                },
                Vec::new(),
                1,
            ));

            let ui = make_ui(model);
            *ui.command_sink.borrow_mut() = Some(Rc::new(|_| Ok(SendDisposition::Queued)));
            let notices = Rc::new(RefCell::new(Vec::<PageOutcomeNotice>::new()));
            let n_c = Rc::clone(&notices);
            ui.page_outcomes
                .subscribe(move |_, notice| n_c.borrow_mut().push(notice.clone()));

            // Old abandoned task + active P1(before=50) + queued successor P2(before=40).
            ui.page_coordinator
                .borrow_mut()
                .note_abandoned_remote_in_flight("peer-e2b".to_owned(), "thr-e2b".to_owned());
            handle_intent(
                &ui,
                UiIntent::DispatchCore(Box::new(UiCommand::LoadRemoteTranscriptPage {
                    host_id: "peer-e2b".to_owned(),
                    shared_workspace_id: Some("sw-e2b".to_owned()),
                    thread_id: "thr-e2b".to_owned(),
                    before_seq: Some(50),
                    after_seq: None,
                    limit: 10,
                })),
            );
            handle_intent(
                &ui,
                UiIntent::DispatchCore(Box::new(UiCommand::LoadRemoteTranscriptPage {
                    host_id: "peer-e2b".to_owned(),
                    shared_workspace_id: Some("sw-e2b".to_owned()),
                    thread_id: "thr-e2b".to_owned(),
                    before_seq: Some(40),
                    after_seq: None,
                    limit: 10,
                })),
            );

            // Old task fails -> confirmation read dispatched & accepted (abandoned=0, twin=1).
            let mut drv = PumpDriver::new();
            let out_err = drv.process_frames(
                &ui,
                vec![SubscriberFrame::Event(SequencedEvent {
                    seq: 1,
                    event: CoreEvent::Error {
                        operation: "LoadRemoteTranscriptPage(peer-e2b/thr-e2b)".to_owned(),
                        message: "old task err".to_owned(),
                    },
                })],
                1,
            );
            assert_eq!(out_err.commands.len(), 1);
            assert!(dispatch_core_command(&ui, out_err.commands[0].clone()).is_ok());
            assert_eq!(
                ui.page_coordinator
                    .borrow()
                    .abandoned_remote_count("peer-e2b", "thr-e2b"),
                0
            );
            assert_eq!(
                ui.page_coordinator
                    .borrow()
                    .remote_duplicate_twin_count("peer-e2b", "thr-e2b"),
                1
            );

            // P1 reply (40..=49, has_more=true) arrives -> P1 lands, P2(before=40) promoted!
            let out_p1 = drv.process_frames(
                &ui,
                vec![SubscriberFrame::Event(SequencedEvent {
                    seq: 2,
                    event: CoreEvent::RemoteThreadResynced {
                        host_id: "peer-e2b".to_owned(),
                        thread_id: "thr-e2b".to_owned(),
                        items: make_seq_items("e2b", 40..=49),
                        latest_seq: Some(59),
                        thread: None,
                        pending_interactions: Vec::new(),
                        reason: RemoteResyncReason::OlderHistoryPage { has_more: true },
                    },
                })],
                2,
            );
            assert_eq!(notices.borrow().len(), 1);
            assert_eq!(notices.borrow()[0].cursor_seq, 50);
            assert_eq!(out_p1.commands.len(), 1);
            assert!(dispatch_core_command(&ui, out_p1.commands[0].clone()).is_ok());

            // Duplicate confirmation reply for P1 (40..=49, has_more=true) arrives while P2(before=40)
            // is in-flight and abandoned == 0 -> MUST NOT pop P2!
            let _ = drv.process_frames(
                &ui,
                vec![SubscriberFrame::Event(SequencedEvent {
                    seq: 3,
                    event: CoreEvent::RemoteThreadResynced {
                        host_id: "peer-e2b".to_owned(),
                        thread_id: "thr-e2b".to_owned(),
                        items: make_seq_items("e2b", 40..=49),
                        latest_seq: Some(59),
                        thread: None,
                        pending_interactions: Vec::new(),
                        reason: RemoteResyncReason::OlderHistoryPage { has_more: true },
                    },
                })],
                3,
            );
            assert!(ui.page_coordinator.borrow().last_page_event_isolated);
            assert_eq!(
                notices.borrow().len(),
                1,
                "E02: duplicate confirmation reply MUST NOT prematurely settle P2"
            );
            assert_eq!(
                ui.page_coordinator
                    .borrow()
                    .peek_remote_in_flight("peer-e2b", "thr-e2b")
                    .map(|(r, _)| r.cursor_seq),
                Some(40)
            );

            // Real P2 reply (30..=39) arrives -> P2 lands cleanly!
            let _ = drv.process_frames(
                &ui,
                vec![SubscriberFrame::Event(SequencedEvent {
                    seq: 4,
                    event: CoreEvent::RemoteThreadResynced {
                        host_id: "peer-e2b".to_owned(),
                        thread_id: "thr-e2b".to_owned(),
                        items: make_seq_items("e2b", 30..=39),
                        latest_seq: Some(59),
                        thread: None,
                        pending_interactions: Vec::new(),
                        reason: RemoteResyncReason::OlderHistoryPage { has_more: false },
                    },
                })],
                4,
            );
            assert_eq!(notices.borrow().len(), 2);
            assert_eq!(notices.borrow()[1].cursor_seq, 40);
            assert!(matches!(
                notices.borrow()[1].outcome,
                PageOutcomeKind::Landed {
                    items_count: 10,
                    ..
                }
            ));
            assert!(!ui.page_coordinator.borrow().has_pending_work());
        });
        owner.dispose();
    }

    #[test]
    fn f15_and_f14_lagged_invalidates_only_lost_generation_preserving_c3_and_pruning_aux_tables() {
        let _prefs_guard = LocalPrefsTestGuard::acquire();
        use std::collections::BTreeMap;
        use workbench_core::model::{InitialStoreSnapshot, ThreadSearchPage};

        let rt = Runtime::default();
        let _entered = rt.enter();
        let (owner, ()) = create_root(|| {
            let mut model = WorkbenchStore::empty_state();
            model
                .threads
                .push(make_local_thread_with_window("thr-f15-a", 50, 59));
            model
                .threads
                .push(make_local_thread_with_window("thr-f15-b", 50, 59));
            model
                .threads
                .push(make_local_thread_with_window("thr-f15-c", 50, 59));

            let ui = make_ui(model);
            *ui.command_sink.borrow_mut() = Some(Rc::new(|_| Ok(SendDisposition::Queued)));
            let notices = Rc::new(RefCell::new(Vec::<PageOutcomeNotice>::new()));
            let n_c = Rc::clone(&notices);
            ui.page_outcomes
                .subscribe(move |_, notice| n_c.borrow_mut().push(notice.clone()));

            // A(gen1) in-flight, B(gen2) queued head, C(gen3) extra queued.
            handle_intent(
                &ui,
                UiIntent::LoadOlderTranscript {
                    consumer: PageConsumer::LibraryInspector,
                    thread_id: "thr-f15-a".to_owned(),
                    before_seq: 50,
                    limit: 50,
                },
            );
            handle_intent(
                &ui,
                UiIntent::LoadOlderTranscript {
                    consumer: PageConsumer::LibraryInspector,
                    thread_id: "thr-f15-b".to_owned(),
                    before_seq: 50,
                    limit: 50,
                },
            );
            handle_intent(
                &ui,
                UiIntent::LoadOlderTranscript {
                    consumer: PageConsumer::LibraryInspector,
                    thread_id: "thr-f15-c".to_owned(),
                    before_seq: 50,
                    limit: 50,
                },
            );
            // B'(gen4) replaces B(gen2) in-place ahead of C(gen3)!
            handle_intent(
                &ui,
                UiIntent::LoadOlderTranscript {
                    consumer: PageConsumer::LibraryInspector,
                    thread_id: "thr-f15-b".to_owned(),
                    before_seq: 45,
                    limit: 50,
                },
            );

            // A(gen1) lands -> B'(gen4) promoted into older_in_flight ahead of C(gen3)!
            let mut drv = PumpDriver::new();
            let out_a = drv.process_frames(
                &ui,
                vec![SubscriberFrame::Event(SequencedEvent {
                    seq: 1,
                    event: CoreEvent::OlderTranscriptPageLoaded(TranscriptPage {
                        thread_id: "thr-f15-a".to_owned(),
                        items: make_seq_items("f15-a", 40..=49),
                        total_items: 100,
                        earliest_seq: Some(40),
                        latest_seq: Some(49),
                        has_more: true,
                        has_newer: false,
                        payload_blobs: Vec::new(),
                    }),
                })],
                1,
            );
            assert_eq!(out_a.commands.len(), 1);
            let meta_b4 = out_a.command_read_metas[0].clone().expect("meta B4");
            assert!(matches!(
                meta_b4,
                ReadTrackMeta::Page {
                    consumer: PageConsumer::LibraryInspector,
                    direction: PageDirection::Older,
                    generation: 4,
                }
            ));
            assert!(dispatch_tracked_read_command(&ui, out_a.commands[0].clone(), meta_b4).is_ok());

            // Lagged hits while B'(gen4) is in-flight! F15: ONLY gen4 is invalidated, NOT C(gen3)!
            let lag_out =
                drv.process_frames(&ui, vec![SubscriberFrame::Lagged { missed_from_seq: 2 }], 2);
            assert!(
                !ui.page_coordinator.borrow().is_generation_valid(
                    PageConsumer::LibraryInspector,
                    PageDirection::Older,
                    4,
                ),
                "lost B'(gen4) must be invalidated"
            );
            assert!(
                ui.page_coordinator.borrow().is_generation_valid(
                    PageConsumer::LibraryInspector,
                    PageDirection::Older,
                    3,
                ),
                "F15: earlier-numbered queued C(gen3) MUST stay valid across Lagged!"
            );

            for rcmd in &lag_out.post_ack_commands {
                drv.recovery.record_command_accepted(&rcmd.meta());
            }
            let init_out = drv.process_frames(
                &ui,
                vec![SubscriberFrame::Event(SequencedEvent {
                    seq: 10,
                    event: CoreEvent::InitialStateLoaded(InitialStoreSnapshot {
                        projects: Vec::new(),
                        threads_page: ThreadSearchPage {
                            query: String::new(),
                            inbox_only: false,
                            threads: Vec::new(),
                            results: Vec::new(),
                            total_matches: 0,
                            page: 0,
                            page_size: 20,
                            has_more: false,
                        },
                        drafts: BTreeMap::new(),
                        draft_payloads: BTreeMap::new(),
                        native_session_files: BTreeMap::new(),
                        thread_worktrees: BTreeMap::new(),
                        thread_forks: BTreeMap::new(),
                        background_host_mode: false,
                        long_session_policy: Default::default(),
                        long_session_enabled_threads: Vec::new(),
                        local_host_identity: None,
                        paired_peers: Vec::new(),
                        shared_workspaces: Vec::new(),
                        peer_relay_url: None,
                        mcp_bridge: Default::default(),
                        agy_workspace_commands: BTreeMap::new(),
                        slash_templates: Vec::new(),
                        harness_defaults: BTreeMap::new(),
                    }),
                })],
                3,
            );
            assert_eq!(
                init_out.commands.len(),
                1,
                "F15: C(gen3) MUST be promoted after InitialStateLoaded"
            );
            let meta_c3 = init_out.command_read_metas[0].clone().expect("meta C3");
            assert!(matches!(
                meta_c3,
                ReadTrackMeta::Page {
                    consumer: PageConsumer::LibraryInspector,
                    direction: PageDirection::Older,
                    generation: 3,
                }
            ));
            assert!(
                dispatch_tracked_read_command(&ui, init_out.commands[0].clone(), meta_c3).is_ok()
            );

            let _ = drv.process_frames(
                &ui,
                vec![SubscriberFrame::Event(SequencedEvent {
                    seq: 11,
                    event: CoreEvent::OlderTranscriptPageLoaded(TranscriptPage {
                        thread_id: "thr-f15-c".to_owned(),
                        items: make_seq_items("f15-c", 40..=49),
                        total_items: 100,
                        earliest_seq: Some(40),
                        latest_seq: Some(49),
                        has_more: false,
                        has_newer: false,
                        payload_blobs: Vec::new(),
                    }),
                })],
                4,
            );
            let c_landed = notices.borrow().iter().any(|n| {
                n.thread_id == "thr-f15-c"
                    && n.generation == 3
                    && matches!(n.outcome, PageOutcomeKind::Landed { .. })
            });
            assert!(c_landed, "F15: C(gen3) must receive Landed(generation=3)");

            // F14: auxiliary maps stay clean and bounded <= 32 across many abandoned targets.
            {
                let mut coord = ui.page_coordinator.borrow_mut();
                assert!(
                    coord.request_workspace_scopes.is_empty(),
                    "F14: request_workspace_scopes must have 0 leaked entries after completion"
                );
                for idx in 0..48 {
                    coord.note_abandoned_remote_in_flight(
                        format!("peer-{idx}"),
                        format!("thr-{idx}"),
                    );
                }
                assert!(
                    coord.abandoned_remote_in_flight_counts.len() <= 32,
                    "F14: abandoned_remote_in_flight_counts must stay bounded <= 32"
                );
            }
        });
        owner.dispose();
    }

    #[test]
    fn g01_and_h10_same_batch_disambiguation_confirm_cancelled_and_aux_caps_enforced() {
        let _prefs_guard = LocalPrefsTestGuard::acquire();
        use workbench_core::model::ActiveRemoteThreadState;
        use workbench_core::peer::{RemoteResyncReason, RemoteThreadSummary};

        let rt = Runtime::default();
        let _entered = rt.enter();
        let (owner, ()) = create_root(|| {
            let make_remote_model = |host: &str, tid: &str| {
                let mut model = WorkbenchStore::empty_state();
                let rem_summary = RemoteThreadSummary {
                    host_id: host.to_owned(),
                    shared_workspace_id: "sw-g01".to_owned(),
                    thread_id: tid.to_owned(),
                    title: format!("远端 {tid}"),
                    harness: workbench_core::model::HarnessKind::Codex,
                    model_id: None,
                    thinking_level: None,
                    state: workbench_core::model::ThreadRunState::Idle,
                    updated_label: "刚刚".to_owned(),
                    updated_at_ms: 1,
                    total_transcript_items: 100,
                    parent_thread_id: None,
                    delegation_request_id: None,
                    delegation_phase: None,
                    pending_interaction_count: 0,
                };
                model.active_remote_thread =
                    Some(ActiveRemoteThreadState::from_opened_with_pending(
                        host.to_owned(),
                        "Peer G01".to_owned(),
                        rem_summary,
                        TranscriptPage {
                            thread_id: tid.to_owned(),
                            items: make_seq_items("g01", 50..=59),
                            total_items: 100,
                            earliest_seq: Some(50),
                            latest_seq: Some(59),
                            has_more: true,
                            has_newer: false,
                            payload_blobs: Vec::new(),
                        },
                        Vec::new(),
                        1,
                    ));
                model
            };

            // 1. Sub-case A: Same-batch `[Old Error, P(before=50) success]` -> ONLY Q(before=40)
            //    is emitted & sent (ZERO duplicate P confirm read!), then Q's error cleanly fails Q.
            {
                let ui = make_ui(make_remote_model("peer-g01a", "thr-g01a"));
                let sent_cursors: Rc<RefCell<Vec<Option<i64>>>> = Rc::new(RefCell::new(Vec::new()));
                {
                    let sc_c = Rc::clone(&sent_cursors);
                    *ui.command_sink.borrow_mut() = Some(Rc::new(move |cmd| {
                        if let UiCommand::LoadRemoteTranscriptPage { before_seq, .. } = cmd {
                            sc_c.borrow_mut().push(before_seq);
                        }
                        Ok(SendDisposition::Queued)
                    }));
                }
                let notices = Rc::new(RefCell::new(Vec::<PageOutcomeNotice>::new()));
                let n_c = Rc::clone(&notices);
                ui.page_outcomes
                    .subscribe(move |_, notice| n_c.borrow_mut().push(notice.clone()));

                ui.page_coordinator
                    .borrow_mut()
                    .note_abandoned_remote_in_flight("peer-g01a".to_owned(), "thr-g01a".to_owned());
                handle_intent(
                    &ui,
                    UiIntent::DispatchCore(Box::new(UiCommand::LoadRemoteTranscriptPage {
                        host_id: "peer-g01a".to_owned(),
                        shared_workspace_id: Some("sw-g01".to_owned()),
                        thread_id: "thr-g01a".to_owned(),
                        before_seq: Some(50),
                        after_seq: None,
                        limit: 10,
                    })),
                );
                handle_intent(
                    &ui,
                    UiIntent::DispatchCore(Box::new(UiCommand::LoadRemoteTranscriptPage {
                        host_id: "peer-g01a".to_owned(),
                        shared_workspace_id: Some("sw-g01".to_owned()),
                        thread_id: "thr-g01a".to_owned(),
                        before_seq: Some(40),
                        after_seq: None,
                        limit: 10,
                    })),
                );
                sent_cursors.borrow_mut().clear();

                let mut drv = PumpDriver::new();
                let out = drv.process_frames(
                    &ui,
                    vec![
                        SubscriberFrame::Event(SequencedEvent {
                            seq: 1,
                            event: CoreEvent::Error {
                                operation: "LoadRemoteTranscriptPage(peer-g01a/thr-g01a)"
                                    .to_owned(),
                                message: "old abandoned error".to_owned(),
                            },
                        }),
                        SubscriberFrame::Event(SequencedEvent {
                            seq: 2,
                            event: CoreEvent::RemoteThreadResynced {
                                host_id: "peer-g01a".to_owned(),
                                thread_id: "thr-g01a".to_owned(),
                                items: make_seq_items("g01a", 40..=49),
                                latest_seq: Some(59),
                                thread: None,
                                pending_interactions: Vec::new(),
                                reason: RemoteResyncReason::OlderHistoryPage { has_more: true },
                            },
                        }),
                    ],
                    1,
                );
                assert_eq!(
                    out.commands.len(),
                    1,
                    "G01: out.commands must contain ONLY Q(before=40), pruning P's confirm read"
                );
                for cmd in out.commands {
                    assert!(dispatch_core_command(&ui, cmd).is_ok());
                }
                assert_eq!(
                    *sent_cursors.borrow(),
                    vec![Some(40)],
                    "G01: dispatch count must be +1 for Q(before=40) ONLY (zero P confirm read!)"
                );
                assert_eq!(
                    ui.page_coordinator
                        .borrow()
                        .remote_duplicate_twin_count("peer-g01a", "thr-g01a"),
                    0
                );
                assert_eq!(notices.borrow().len(), 1);
                assert_eq!(notices.borrow()[0].cursor_seq, 50);
                assert!(matches!(
                    notices.borrow()[0].outcome,
                    PageOutcomeKind::Landed { .. }
                ));

                // Q's own error cleanly fails Q (single terminal notice).
                let _ = drv.process_frames(
                    &ui,
                    vec![SubscriberFrame::Event(SequencedEvent {
                        seq: 3,
                        event: CoreEvent::Error {
                            operation: "LoadRemoteTranscriptPage(peer-g01a/thr-g01a)".to_owned(),
                            message: "real Q error".to_owned(),
                        },
                    })],
                    2,
                );
                assert_eq!(notices.borrow().len(), 2);
                assert_eq!(notices.borrow()[1].cursor_seq, 40);
                assert!(matches!(
                    notices.borrow()[1].outcome,
                    PageOutcomeKind::Failed { .. }
                ));
            }

            // 2. Sub-case B: Same-batch `[Old Error, P real Error]` -> ONLY Q(before=40) sent,
            //    P gets 1 Failed, and Q's real page cleanly lands!
            {
                let ui = make_ui(make_remote_model("peer-g01b", "thr-g01b"));
                let sent_cursors: Rc<RefCell<Vec<Option<i64>>>> = Rc::new(RefCell::new(Vec::new()));
                {
                    let sc_c = Rc::clone(&sent_cursors);
                    *ui.command_sink.borrow_mut() = Some(Rc::new(move |cmd| {
                        if let UiCommand::LoadRemoteTranscriptPage { before_seq, .. } = cmd {
                            sc_c.borrow_mut().push(before_seq);
                        }
                        Ok(SendDisposition::Queued)
                    }));
                }
                let notices = Rc::new(RefCell::new(Vec::<PageOutcomeNotice>::new()));
                let n_c = Rc::clone(&notices);
                ui.page_outcomes
                    .subscribe(move |_, notice| n_c.borrow_mut().push(notice.clone()));

                ui.page_coordinator
                    .borrow_mut()
                    .note_abandoned_remote_in_flight("peer-g01b".to_owned(), "thr-g01b".to_owned());
                handle_intent(
                    &ui,
                    UiIntent::DispatchCore(Box::new(UiCommand::LoadRemoteTranscriptPage {
                        host_id: "peer-g01b".to_owned(),
                        shared_workspace_id: Some("sw-g01".to_owned()),
                        thread_id: "thr-g01b".to_owned(),
                        before_seq: Some(50),
                        after_seq: None,
                        limit: 10,
                    })),
                );
                handle_intent(
                    &ui,
                    UiIntent::DispatchCore(Box::new(UiCommand::LoadRemoteTranscriptPage {
                        host_id: "peer-g01b".to_owned(),
                        shared_workspace_id: Some("sw-g01".to_owned()),
                        thread_id: "thr-g01b".to_owned(),
                        before_seq: Some(40),
                        after_seq: None,
                        limit: 10,
                    })),
                );
                sent_cursors.borrow_mut().clear();

                let mut drv = PumpDriver::new();
                let out = drv.process_frames(
                    &ui,
                    vec![
                        SubscriberFrame::Event(SequencedEvent {
                            seq: 1,
                            event: CoreEvent::Error {
                                operation: "LoadRemoteTranscriptPage(peer-g01b/thr-g01b)"
                                    .to_owned(),
                                message: "old error".to_owned(),
                            },
                        }),
                        SubscriberFrame::Event(SequencedEvent {
                            seq: 2,
                            event: CoreEvent::Error {
                                operation: "LoadRemoteTranscriptPage(peer-g01b/thr-g01b)"
                                    .to_owned(),
                                message: "real P error".to_owned(),
                            },
                        }),
                    ],
                    1,
                );
                assert_eq!(out.commands.len(), 1);
                for cmd in out.commands {
                    assert!(dispatch_core_command(&ui, cmd).is_ok());
                }
                assert_eq!(*sent_cursors.borrow(), vec![Some(40)]);
                assert_eq!(notices.borrow().len(), 1);
                assert_eq!(notices.borrow()[0].cursor_seq, 50);
                assert!(matches!(
                    notices.borrow()[0].outcome,
                    PageOutcomeKind::Failed { .. }
                ));

                // Q's real page lands cleanly!
                let _ = drv.process_frames(
                    &ui,
                    vec![SubscriberFrame::Event(SequencedEvent {
                        seq: 3,
                        event: CoreEvent::RemoteThreadResynced {
                            host_id: "peer-g01b".to_owned(),
                            thread_id: "thr-g01b".to_owned(),
                            items: make_seq_items("g01b", 30..=39),
                            latest_seq: Some(59),
                            thread: None,
                            pending_interactions: Vec::new(),
                            reason: RemoteResyncReason::OlderHistoryPage { has_more: false },
                        },
                    })],
                    2,
                );
                assert_eq!(notices.borrow().len(), 2);
                assert_eq!(notices.borrow()[1].cursor_seq, 40);
                assert!(matches!(
                    notices.borrow()[1].outcome,
                    PageOutcomeKind::Landed { .. }
                ));
            }

            // 3. Sub-case C: Same-batch `[Old Error, RemoteThreadClosed]` -> 0 commands sent!
            //    Plus backpressure send-time guard + H10 hard caps!
            {
                let ui = make_ui(make_remote_model("peer-g01c", "thr-g01c"));
                let sent_pages = Rc::new(Cell::new(0usize));
                {
                    let sp_c = Rc::clone(&sent_pages);
                    *ui.command_sink.borrow_mut() = Some(Rc::new(move |cmd| {
                        if matches!(cmd, UiCommand::LoadRemoteTranscriptPage { .. }) {
                            sp_c.set(sp_c.get() + 1);
                        }
                        Ok(SendDisposition::Queued)
                    }));
                }
                let notices = Rc::new(RefCell::new(Vec::<PageOutcomeNotice>::new()));
                let n_c = Rc::clone(&notices);
                ui.page_outcomes
                    .subscribe(move |_, notice| n_c.borrow_mut().push(notice.clone()));

                ui.page_coordinator
                    .borrow_mut()
                    .note_abandoned_remote_in_flight("peer-g01c".to_owned(), "thr-g01c".to_owned());
                handle_intent(
                    &ui,
                    UiIntent::DispatchCore(Box::new(UiCommand::LoadRemoteTranscriptPage {
                        host_id: "peer-g01c".to_owned(),
                        shared_workspace_id: Some("sw-g01".to_owned()),
                        thread_id: "thr-g01c".to_owned(),
                        before_seq: Some(50),
                        after_seq: None,
                        limit: 10,
                    })),
                );
                sent_pages.set(0);

                let mut drv = PumpDriver::new();
                let out = drv.process_frames(
                    &ui,
                    vec![
                        SubscriberFrame::Event(SequencedEvent {
                            seq: 1,
                            event: CoreEvent::Error {
                                operation: "LoadRemoteTranscriptPage(peer-g01c/thr-g01c)"
                                    .to_owned(),
                                message: "old error".to_owned(),
                            },
                        }),
                        SubscriberFrame::Event(SequencedEvent {
                            seq: 2,
                            event: CoreEvent::RemoteThreadClosed {
                                host_id: "peer-g01c".to_owned(),
                                thread_id: "thr-g01c".to_owned(),
                            },
                        }),
                    ],
                    1,
                );
                assert!(
                    out.commands.is_empty(),
                    "G01: same-batch RemoteThreadClosed must prune pending confirm read"
                );
                assert_eq!(sent_pages.get(), 0);
                assert_eq!(notices.borrow().len(), 1);
                assert!(matches!(
                    notices.borrow()[0].outcome,
                    PageOutcomeKind::Failed { .. }
                ));

                // Stale backpressured LoadRemoteTranscriptPage with no pending slot sends 0!
                ui.pending_backpressure
                    .borrow_mut()
                    .push(crate::store::BackpressuredCommand::new(
                        UiCommand::LoadRemoteTranscriptPage {
                            host_id: "peer-g01c".to_owned(),
                            shared_workspace_id: Some("sw-g01".to_owned()),
                            thread_id: "thr-g01c".to_owned(),
                            before_seq: Some(50),
                            after_seq: None,
                            limit: 10,
                        },
                        true,
                    ));
                assert_eq!(retry_backpressured_commands(&ui), 0);
                assert_eq!(sent_pages.get(), 0);

                // H10: hard caps on `invalidated_generations` (<= 256) and remote aux maps (<= 32)
                // even when all targets have active slots!
                let mut coord = ui.page_coordinator.borrow_mut();
                for g in 1..=300u64 {
                    coord.record_invalidated_generation(
                        PageConsumer::Transcript,
                        PageDirection::Older,
                        g,
                    );
                }
                assert!(
                    coord.invalidated_generations.len() <= 256,
                    "H10: invalidated_generations must be strictly capped <= 256"
                );
                assert!(
                    coord.invalidated_generations.contains(&(
                        PageConsumer::Transcript,
                        PageDirection::Older,
                        300
                    )),
                    "H10: newest invalidated generations must be preserved when evicting oldest"
                );
                // J11: inserting a new invalidated generation from a DIFFERENT consumer/direction
                // into a full 256-entry table MUST NEVER evict the newly inserted entry itself!
                coord.inspector_older_generation = 10;
                coord.record_invalidated_generation(
                    PageConsumer::LibraryInspector,
                    PageDirection::Older,
                    1,
                );
                assert_eq!(
                    coord.invalidated_generations.len(),
                    256,
                    "J11: invalidated_generations stays strictly <= 256"
                );
                assert!(
                    coord.invalidated_generations.contains(&(
                        PageConsumer::LibraryInspector,
                        PageDirection::Older,
                        1
                    )),
                    "J11: newly inserted cross-consumer invalidated generation must NOT be self-evicted"
                );
                assert!(
                    !coord.is_generation_valid(
                        PageConsumer::LibraryInspector,
                        PageDirection::Older,
                        1
                    ),
                    "J11: newly invalidated generation must still be rejected as invalid"
                );
                // L10 + N09: backfilling an absent out-of-order generation into a full 256-entry
                // table must genuinely evict the oldest strictly older entry (`2`) in the same
                // group while preserving newer entries, and when all same-group entries are newer
                // than the inserted generation it must evict the oldest cross-group older entry.
                coord.invalidated_generations.clear();
                coord.transcript_older_generation = 600;
                coord.transcript_older_min_valid_gen = 1;
                coord.inspector_older_generation = 600;
                coord.inspector_older_min_valid_gen = 1;
                for g in (1..=257u64).map(|i| i * 2).filter(|&g| g != 100) {
                    coord.record_invalidated_generation(
                        PageConsumer::Transcript,
                        PageDirection::Older,
                        g,
                    );
                }
                assert_eq!(coord.invalidated_generations.len(), 256);
                assert!(coord.is_generation_valid(
                    PageConsumer::Transcript,
                    PageDirection::Older,
                    100
                ));
                assert!(!coord.is_generation_valid(
                    PageConsumer::Transcript,
                    PageDirection::Older,
                    2
                ));
                coord.record_invalidated_generation(
                    PageConsumer::Transcript,
                    PageDirection::Older,
                    100,
                );
                assert_eq!(coord.invalidated_generations.len(), 256);
                assert!(
                    !coord.is_generation_valid(PageConsumer::Transcript, PageDirection::Older, 100),
                    "N09: backfilled missing generation 100 must be recorded and invalidated"
                );
                assert!(
                    coord.is_generation_valid(PageConsumer::Transcript, PageDirection::Older, 2),
                    "N09: oldest strictly older same-group victim 2 must be evicted"
                );
                assert!(
                    !coord.is_generation_valid(PageConsumer::Transcript, PageDirection::Older, 514),
                    "N09: newer generation 514 must not be evicted when older entries exist"
                );
                // N09 cross-group fallback: all same-group entries > 100, cross-group victim 50 < 100.
                coord.invalidated_generations.clear();
                for g in 200..455u64 {
                    coord.record_invalidated_generation(
                        PageConsumer::Transcript,
                        PageDirection::Older,
                        g,
                    );
                }
                coord.record_invalidated_generation(
                    PageConsumer::LibraryInspector,
                    PageDirection::Older,
                    50,
                );
                assert_eq!(coord.invalidated_generations.len(), 256);
                coord.record_invalidated_generation(
                    PageConsumer::Transcript,
                    PageDirection::Older,
                    100,
                );
                assert_eq!(coord.invalidated_generations.len(), 256);
                assert!(!coord.is_generation_valid(
                    PageConsumer::Transcript,
                    PageDirection::Older,
                    100
                ));
                assert!(
                    coord.is_generation_valid(
                        PageConsumer::LibraryInspector,
                        PageDirection::Older,
                        50
                    ),
                    "N09: cross-group older victim 50 must be evicted when all same-group entries > 100"
                );
                assert!(!coord.is_generation_valid(
                    PageConsumer::Transcript,
                    PageDirection::Older,
                    200
                ));
                for idx in 0..40usize {
                    let h = format!("peer-h10-{idx:02}");
                    let t = format!("thr-h10-{idx:02}");
                    coord.remote_in_flight_pages.push_back((
                        crate::store::ActivePageRequest {
                            consumer: PageConsumer::Transcript,
                            host_id: Some(h.clone()),
                            thread_id: t.clone(),
                            direction: PageDirection::Older,
                            cursor_seq: 10,
                            limit: 10,
                            until_seq: None,
                            generation: (idx as u64) + 1,
                        },
                        None,
                    ));
                    coord.note_abandoned_remote_in_flight(h.clone(), t.clone());
                    coord.note_remote_duplicate_twin(h, t);
                }
                assert!(
                    coord.abandoned_remote_in_flight_counts.len() <= 32,
                    "H10: abandoned_remote_in_flight_counts must stay strictly <= 32 even with active slots"
                );
                assert!(
                    coord.remote_duplicate_twin_counts.len() <= 32,
                    "H10: remote_duplicate_twin_counts must stay strictly <= 32 even with active slots"
                );
            }

            // 4. Sub-case D & E (R-213m P1-1): Same-batch `[P ok promoting queued Q, ThreadSelected(local)]`
            //    AND `[P ok promoting queued Q, RemoteThreadClosed]`:
            //    Q MUST be pruned from `out.commands` (0 sends), `transport_disconnected` MUST
            //    stay `false`, NO `"core-disconnected"` Toast, and pre-queued approval/import locks
            //    MUST stay intact; direct stale `dispatch_core_command(LoadRemoteTranscriptPage)`
            //    also returns `Ok(Coalesced)` with 0 sends and 0 disconnect side effects!
            for close_via_local_select in [true, false] {
                let host = if close_via_local_select {
                    "peer-g01d"
                } else {
                    "peer-g01e"
                };
                let tid = if close_via_local_select {
                    "thr-g01d"
                } else {
                    "thr-g01e"
                };
                let mut m = make_remote_model(host, tid);
                let local_thr = make_local_thread_with_window("thr-local-switch", 1, 10);
                m.threads.push(local_thr.clone());
                let ui = make_ui(m);
                let sent_pages = Rc::new(Cell::new(0usize));
                {
                    let sp_c = Rc::clone(&sent_pages);
                    *ui.command_sink.borrow_mut() = Some(Rc::new(move |cmd| {
                        if matches!(cmd, UiCommand::LoadRemoteTranscriptPage { .. }) {
                            sp_c.set(sp_c.get() + 1);
                        }
                        Ok(SendDisposition::Queued)
                    }));
                }

                // Pre-arm a queued approval lock to verify no fake disconnect wipes it!
                let queued_key = crate::store::SharedInteractionKey {
                    host_id: None,
                    shared_workspace_id: None,
                    thread_id: "thr-local-switch".to_owned(),
                    interaction_id: "ia-keep".to_owned(),
                };
                let tok = ui
                    .begin_interaction_submission_with_token(queued_key.clone())
                    .expect("acquire keep lock");
                ui.record_queued_approval_attempt(queued_key.clone(), tok);

                // P(before=50) in flight, Q(before=40) queued.
                handle_intent(
                    &ui,
                    UiIntent::DispatchCore(Box::new(UiCommand::LoadRemoteTranscriptPage {
                        host_id: host.to_owned(),
                        shared_workspace_id: Some("sw-g01".to_owned()),
                        thread_id: tid.to_owned(),
                        before_seq: Some(50),
                        after_seq: None,
                        limit: 10,
                    })),
                );
                handle_intent(
                    &ui,
                    UiIntent::DispatchCore(Box::new(UiCommand::LoadRemoteTranscriptPage {
                        host_id: host.to_owned(),
                        shared_workspace_id: Some("sw-g01".to_owned()),
                        thread_id: tid.to_owned(),
                        before_seq: Some(40),
                        after_seq: None,
                        limit: 10,
                    })),
                );
                sent_pages.set(0);

                let second_event = if close_via_local_select {
                    CoreEvent::ThreadSelected {
                        thread: local_thr,
                        tail_page: TranscriptPage {
                            thread_id: "thr-local-switch".to_owned(),
                            items: make_seq_items("loc", 1..=10),
                            total_items: 10,
                            earliest_seq: Some(1),
                            latest_seq: Some(10),
                            has_more: false,
                            has_newer: false,
                            payload_blobs: Vec::new(),
                        },
                        draft: None,
                        usage: None,
                    }
                } else {
                    CoreEvent::RemoteThreadClosed {
                        host_id: host.to_owned(),
                        thread_id: tid.to_owned(),
                    }
                };
                let mut drv = PumpDriver::new();
                let out = drv.process_frames(
                    &ui,
                    vec![
                        SubscriberFrame::Event(SequencedEvent {
                            seq: 1,
                            event: CoreEvent::RemoteThreadResynced {
                                host_id: host.to_owned(),
                                thread_id: tid.to_owned(),
                                items: make_seq_items("g01de", 40..=49),
                                latest_seq: Some(59),
                                thread: None,
                                pending_interactions: Vec::new(),
                                reason: RemoteResyncReason::OlderHistoryPage { has_more: true },
                            },
                        }),
                        SubscriberFrame::Event(SequencedEvent {
                            seq: 2,
                            event: second_event,
                        }),
                    ],
                    1,
                );
                assert!(
                    !out.commands
                        .iter()
                        .any(|c| matches!(c, UiCommand::LoadRemoteTranscriptPage { .. })),
                    "P1-1: drained successor Q must be pruned from out.commands"
                );
                for cmd in out.commands {
                    assert!(dispatch_core_command(&ui, cmd).is_ok());
                }
                // Even a direct stale dispatch of Q must return Ok(Coalesced) with 0 sends and
                // ZERO global transport-disconnect side effects!
                let stale_res = dispatch_core_command(
                    &ui,
                    UiCommand::LoadRemoteTranscriptPage {
                        host_id: host.to_owned(),
                        shared_workspace_id: Some("sw-g01".to_owned()),
                        thread_id: tid.to_owned(),
                        before_seq: Some(40),
                        after_seq: None,
                        limit: 10,
                    },
                );
                assert!(matches!(stale_res, Ok(SendDisposition::Coalesced)));
                assert_eq!(
                    sent_pages.get(),
                    0,
                    "P1-1: drained successor Q must send 0 times"
                );
                assert!(
                    !*ui.transport_disconnected.borrow(),
                    "P1-1: drained remote page MUST NOT set transport_disconnected = true"
                );
                assert!(
                    ui.toast
                        .borrow()
                        .current()
                        .is_none_or(|t| !t.message.contains("后台核心已断开")),
                    "P1-1: drained remote page MUST NOT emit core-disconnected Toast"
                );
                assert_eq!(
                    ui.interaction_submission_state(&queued_key),
                    Some(crate::store::SharedSubmissionState::InFlight),
                    "P1-1: pre-queued approval lock MUST remain intact"
                );
            }
        });
        owner.dispose();
    }
}
