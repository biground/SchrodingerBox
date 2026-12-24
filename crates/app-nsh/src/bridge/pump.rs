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

use crate::contracts::{LatencyFlushKind, RenderLatencySample, UiIntent, record_render_latency};
use crate::store::{DirtyFlags, UiStore};
use crate::theme::{TOAST_DEFAULT_DURATION, ToastTone};
use crate::window::TrayCommand;

use super::dispatch::{dispatch_core_command, handle_intent, retry_backpressured_commands};
use super::ingress::{CoreIngress, INITIAL_SNAPSHOT_TIMEOUT, build_startup_commands};
use super::recovery::{RecoveryCommand, RecoveryCoordinator, SeqCheck, SequenceTracker};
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
    local_first_received_at: Option<Instant>,
    remote_first_received_at: Option<Instant>,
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
            local_first_received_at: None,
            remote_first_received_at: None,
        }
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
    /// and `budget` **including reduction time** (`F8`). Any frames remaining once the budget is
    /// exhausted are returned untouched in `outcome.unprocessed_frames` so the caller preserves
    /// them at the front of the local FIFO and yields to the engine.
    pub fn process_frames_with_budget(
        &mut self,
        ui: &UiStore,
        frames: Vec<SubscriberFrame<SequencedEvent>>,
        now_ms: u64,
        max_frames: usize,
        budget: Duration,
    ) -> PumpStepOutcome {
        let mut dirty = DirtyFlags::default();
        let mut effects = Vec::new();
        let mut outcome = PumpStepOutcome::default();
        let turn_start = Instant::now();
        let mut processed = 0usize;
        let mut iter = frames.into_iter();

        while let Some(frame) = iter.next() {
            if self.stopped {
                break;
            }
            let frame_received_at = Instant::now();
            match frame {
                SubscriberFrame::Lagged { missed_from_seq } => {
                    // 1. Flush all already-received buffered deltas BEFORE entering recovery.
                    self.flush_all_streams_with_kind(
                        ui,
                        LatencyFlushKind::Boundary,
                        frame_received_at,
                        &mut dirty,
                    );
                    if let Some(rem_flush) = self.remote_stream.clear() {
                        let received_at = self
                            .remote_first_received_at
                            .take()
                            .unwrap_or(frame_received_at);
                        self.commit_remote_flushes(
                            ui,
                            vec![rem_flush],
                            received_at,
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

                    // 3. Start a new generation and IMMEDIATELY discard any stale-generation
                    //    recovery commands accumulated earlier in this same batch (`F4`).
                    let (active_local, active_remote) = active_reload_targets(ui);
                    let rcmd = {
                        let mut metrics = ui.metrics.borrow_mut();
                        self.recovery.begin_resync(
                            Some(missed_from_seq),
                            active_local,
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
                                outcome.unprocessed_frames.extend(iter);
                                break;
                            }
                            continue;
                        }
                        SeqCheck::Accepted => {}
                        SeqCheck::AcceptedWithGap { .. } => {
                            // Forward gap without explicit Lagged: flush prefix and start recovery
                            // WITHOUT calling `ack_resync()` (`WO-200 §6.3`).
                            self.flush_all_streams_with_kind(
                                ui,
                                LatencyFlushKind::Boundary,
                                frame_received_at,
                                &mut dirty,
                            );
                            if !self.recovery.is_recovering() {
                                let (active_local, active_remote) = active_reload_targets(ui);
                                let rcmd = {
                                    let mut metrics = ui.metrics.borrow_mut();
                                    self.recovery.begin_resync(
                                        None,
                                        active_local,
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
                            outcome.unprocessed_frames.extend(iter);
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
                }
            }

            processed += 1;
            if processed >= max_frames || turn_start.elapsed() >= budget {
                outcome.unprocessed_frames.extend(iter);
                break;
            }
        }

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
                        let recv = self.remote_first_received_at.take().unwrap_or(turn_start);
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
                        let recv = self.remote_first_received_at.take().unwrap_or(turn_start);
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
                    outcome.commands.push(*cmd);
                }
                other => {
                    apply_ui_effect_immediate(ui, other);
                }
            }
        }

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
                let earliest = self.local_first_received_at.unwrap_or(received_at);
                let flushes = self.local_stream.push_delta(
                    seq,
                    &thread_id,
                    &item_id,
                    StreamDeltaKind::AssistantText,
                    &delta,
                    now_ms,
                );
                self.update_local_received_watermark(received_at);
                self.commit_local_flushes(
                    ui,
                    flushes,
                    earliest,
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
                let earliest = self.local_first_received_at.unwrap_or(received_at);
                let flushes = self
                    .local_stream
                    .push_delta(seq, &thread_id, &item_id, kind, &delta, now_ms);
                self.update_local_received_watermark(received_at);
                self.commit_local_flushes(
                    ui,
                    flushes,
                    earliest,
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
                let earliest = self.local_first_received_at.unwrap_or(received_at);
                let flushes = self.local_stream.push_delta(
                    seq,
                    &thread_id,
                    &item_id,
                    StreamDeltaKind::ToolOutput,
                    &delta,
                    now_ms,
                );
                self.update_local_received_watermark(received_at);
                self.commit_local_flushes(
                    ui,
                    flushes,
                    earliest,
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
                let earliest = self.remote_first_received_at.unwrap_or(received_at);
                let flushes = self.remote_stream.push_delta(
                    seq,
                    &host_id,
                    &thread_id,
                    &item_id,
                    StreamDeltaKind::AssistantText,
                    &delta,
                    now_ms,
                );
                self.update_remote_received_watermark(received_at);
                self.commit_remote_flushes(
                    ui,
                    flushes,
                    earliest,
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
                let earliest = self.remote_first_received_at.unwrap_or(received_at);
                let flushes = self
                    .remote_stream
                    .push_delta(seq, &host_id, &thread_id, &item_id, kind, &delta, now_ms);
                self.update_remote_received_watermark(received_at);
                self.commit_remote_flushes(
                    ui,
                    flushes,
                    earliest,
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
                let earliest = self.remote_first_received_at.unwrap_or(received_at);
                let flushes = self.remote_stream.push_delta(
                    seq,
                    &host_id,
                    &thread_id,
                    &item_id,
                    StreamDeltaKind::ToolOutput,
                    &delta,
                    now_ms,
                );
                self.update_remote_received_watermark(received_at);
                self.commit_remote_flushes(
                    ui,
                    flushes,
                    earliest,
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
                let opened_remote_scope = match &other {
                    CoreEvent::RemoteThreadOpened {
                        host_id, thread, ..
                    } => Some((host_id.clone(), thread.thread_id.clone())),
                    _ => None,
                };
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
                reduce(ui, other, dirty, effects);
                if let Some((host_id, thread_id)) = opened_remote_scope
                    && let Some(prev) = self.remote_stream.bind_scope(host_id, thread_id)
                {
                    let recv = self.remote_first_received_at.take().unwrap_or(received_at);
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
                            let prefs_snapshot = ui.preferences.get_untracked();
                            if let Some(rcmd) = self
                                .recovery
                                .on_initial_state_loaded(frame_gen, &prefs_snapshot)
                            {
                                outcome.recovery_commands.push(rcmd);
                            }
                            ui.signals.recovery_error.set(None);
                        }
                        InBandRecoveryAdvance::PinnedHydrated => {
                            if let Some(rcmd) = self.recovery.on_pinned_threads_hydrated(frame_gen)
                            {
                                outcome.recovery_commands.push(rcmd);
                            }
                        }
                        InBandRecoveryAdvance::ActiveThread { local_id, remote } => {
                            let remote_ref = remote.as_ref().map(|(h, t)| (h.as_str(), t.as_str()));
                            if self.recovery.on_active_thread_reloaded(
                                frame_gen,
                                local_id.as_deref(),
                                remote_ref,
                            ) {
                                ui.signals.recovery_error.set(None);
                            }
                        }
                        InBandRecoveryAdvance::Failure { operation, message } => {
                            if let Some(err) =
                                self.recovery.on_recovery_failure(&operation, &message)
                            {
                                ui.signals.recovery_error.set(Some(err));
                                dirty.app = true;
                            }
                        }
                    }
                }
                let mut metrics = ui.metrics.borrow_mut();
                self.tracker.mark_applied(seq, &mut metrics);
            }
        }
    }

    fn update_local_received_watermark(&mut self, received_at: Instant) {
        if self.local_stream.has_pending() {
            if self.local_first_received_at.is_none() {
                self.local_first_received_at = Some(received_at);
            }
        } else {
            self.local_first_received_at = None;
        }
    }

    fn update_remote_received_watermark(&mut self, received_at: Instant) {
        if self.remote_stream.has_pending() {
            if self.remote_first_received_at.is_none() {
                self.remote_first_received_at = Some(received_at);
            }
        } else {
            self.remote_first_received_at = None;
        }
    }

    fn commit_local_flushes(
        &mut self,
        ui: &UiStore,
        flushes: Vec<super::stream::LocalStreamFlush>,
        received_at: Instant,
        flush_kind: LatencyFlushKind,
        dirty: &mut DirtyFlags,
    ) {
        for flush in flushes {
            match apply_local_stream_flush(ui, &flush, dirty) {
                StreamFlushOutcome::Applied => {
                    let reduced_at = Instant::now();
                    {
                        let mut metrics = ui.metrics.borrow_mut();
                        metrics.committed_chunks = metrics.committed_chunks.saturating_add(1);
                        self.tracker.mark_applied(flush.max_seq, &mut metrics);
                    }
                    record_render_latency(RenderLatencySample {
                        min_seq: flush.min_seq,
                        seq: flush.max_seq,
                        received_at,
                        enqueued_at: received_at,
                        reduced_at,
                        presented_at: None,
                        window_id: "workbench",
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
        received_at: Instant,
        flush_kind: LatencyFlushKind,
        dirty: &mut DirtyFlags,
    ) {
        for flush in flushes {
            match apply_remote_stream_flush(ui, &flush, dirty) {
                StreamFlushOutcome::Applied => {
                    let reduced_at = Instant::now();
                    {
                        let mut metrics = ui.metrics.borrow_mut();
                        metrics.committed_chunks = metrics.committed_chunks.saturating_add(1);
                        self.tracker.mark_applied(flush.max_seq, &mut metrics);
                    }
                    record_render_latency(RenderLatencySample {
                        min_seq: flush.min_seq,
                        seq: flush.max_seq,
                        received_at,
                        enqueued_at: received_at,
                        reduced_at,
                        presented_at: None,
                        window_id: "workbench",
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
            let received_at = self
                .local_first_received_at
                .take()
                .unwrap_or(fallback_received_at);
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
            let received_at = self
                .remote_first_received_at
                .take()
                .unwrap_or(fallback_received_at);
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
            let received_at = self.local_first_received_at.take().unwrap_or(now);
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
            let received_at = self.remote_first_received_at.take().unwrap_or(now);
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

fn active_reload_targets(
    ui: &UiStore,
) -> (Option<String>, Option<(String, String, Option<String>)>) {
    let model = ui.model.borrow();
    let remote = model.active_remote_thread.as_ref().map(|r| {
        (
            r.host_id.clone(),
            r.summary.thread_id.clone(),
            (!r.shared_workspace_id.is_empty()).then(|| r.shared_workspace_id.clone()),
        )
    });
    (model.active_thread_id.clone(), remote)
}

/// Commands, generation-tagged recovery commands, resync flags, and budget-overflow frames
/// emitted by one [`PumpDriver::process_frames_with_budget`] step (`F4`, `F8`).
#[derive(Debug, Default)]
pub struct PumpStepOutcome {
    pub needs_ack_resync: bool,
    pub post_ack_commands: Vec<RecoveryCommand>,
    pub recovery_commands: Vec<RecoveryCommand>,
    pub commands: Vec<UiCommand>,
    pub unprocessed_frames: Vec<SubscriberFrame<SequencedEvent>>,
}

/// Evaluates the one-shot initial-snapshot startup watchdog (`F4`).
///
/// - If `initial_state_loaded` is already `true` or shutdown has started -> no-op.
/// - If `core.is_running()` is `false` -> records explicit startup failure + Toast.
/// - If `core.is_running()` is `true` -> dispatches a single bounded `LoadInitialState` retry.
pub fn evaluate_initial_snapshot_watchdog(ui: &UiStore) -> bool {
    if *ui.initial_state_loaded.borrow() || *ui.shutdown_closing.borrow() {
        return false;
    }
    let core_alive = ui.core.as_ref().is_some_and(|c| c.is_running());
    if !core_alive {
        let msg = "后台核心启动失败或已提前退出，未能加载初始状态".to_owned();
        ui.transient.borrow_mut().startup_error = Some(msg.clone());
        ui.signals.recovery_error.set(Some(msg.clone()));
        let id = ui.toast.borrow_mut().show_deduped(
            "startup-initial-snapshot-failed",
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

/// Installs the live [`CoreIngress`] startup handshake, spawns the single-consumer NSH async
/// event pump, and arms the one-shot initial-snapshot timeout watchdog under `ui.app_owner`.
pub fn install_core_pump(ingress: CoreIngress, ui: Rc<UiStore>) {
    let prefs = ui.preferences.get_untracked();
    for cmd in build_startup_commands(&prefs) {
        let _ = dispatch_core_command(&ui, cmd);
    }
    spawn_event_pump(ingress.events, Rc::clone(&ui));

    // One-shot initial-snapshot timeout watchdog (`F4`): runs strictly under App root owner.
    let ui_weak = Rc::downgrade(&ui);
    ui.app_owner.run(|| {
        spawn(async move {
            timer(INITIAL_SNAPSHOT_TIMEOUT).await;
            if let Some(ui_live) = ui_weak.upgrade() {
                let _ = evaluate_initial_snapshot_watchdog(&ui_live);
            }
        });
    });
}

/// Spawns the zero-idle-redraw NSH event pump consuming `rx` on the engine thread.
pub fn spawn_event_pump(rx: EventSubscription<SequencedEvent>, ui: Rc<UiStore>) {
    let driver = Rc::new(RefCell::new(PumpDriver::new()));
    let tail_task: Rc<RefCell<Option<Spawned<()>>>> = Rc::new(RefCell::new(None));
    let retry_task: Rc<RefCell<Option<Spawned<()>>>> = Rc::new(RefCell::new(None));
    let toast_task: Rc<RefCell<Option<Spawned<()>>>> = Rc::new(RefCell::new(None));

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

    // Register recovery target update hook using `Weak<UiStore>` so user thread switches during
    // active recovery refresh the expected reload target immediately (`F4`).
    {
        let drv_target = Rc::clone(&driver);
        *ui.recovery_target_hook.borrow_mut() = Some(Rc::new(move |local, remote| {
            if let Ok(mut drv) = drv_target.try_borrow_mut() {
                drv.recovery.update_user_target(local, remote);
            }
        }));
    }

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
    let ui_loop = Rc::clone(&ui);

    ui.app_owner.run(|| {
        spawn(async move {
            let mut overflow: VecDeque<SubscriberFrame<SequencedEvent>> = VecDeque::new();

            loop {
                if driver_loop.borrow().stopped {
                    break;
                }

                // 1. Sleep strictly on `rx.recv_async().await` when idle (zero polling).
                let first = if let Some(front) = overflow.pop_front() {
                    front
                } else {
                    match rx.recv_async().await {
                        Some(frame) => frame,
                        None => {
                            let err = driver_loop
                                .borrow_mut()
                                .recovery
                                .on_recovery_failure("CoreDisconnected", "事件通道已关闭");
                            if let Some(msg) = err {
                                ui_loop.signals.recovery_error.set(Some(msg));
                            }
                            break;
                        }
                    }
                };

                // 2. Pull up to `PUMP_MAX_BATCH_FRAMES` frames; reduction budget is enforced
                //    jointly inside `process_frames_with_budget` (`F8`).
                let mut batch_frames = Vec::with_capacity(32);
                batch_frames.push(first);
                while batch_frames.len() < PUMP_MAX_BATCH_FRAMES {
                    if let Some(front) = overflow.pop_front() {
                        batch_frames.push(front);
                    } else if let Some(next) = rx.try_recv() {
                        batch_frames.push(next);
                    } else {
                        break;
                    }
                }

                // 3. Process batch under short RefCell borrow enforcing BOTH frame & 2ms
                //    reduction budget (`F8`). Push any unprocessed frames back to FIFO front!
                let outcome = {
                    let mut drv = driver_loop.borrow_mut();
                    let now_ms = drv.now_ms();
                    drv.process_frames_with_budget(
                        &ui_loop,
                        batch_frames,
                        now_ms,
                        PUMP_MAX_BATCH_FRAMES,
                        PUMP_BATCH_BUDGET,
                    )
                };
                if !outcome.unprocessed_frames.is_empty() {
                    for frame in outcome.unprocessed_frames.into_iter().rev() {
                        overflow.push_front(frame);
                    }
                }

                // 4. Execute `ack_resync()` strictly BEFORE post-ack recovery commands, and
                //    re-validate generation & target immediately prior to dispatch (`F4`).
                if outcome.needs_ack_resync {
                    rx.ack_resync();
                    for rcmd in outcome.post_ack_commands {
                        if driver_loop.borrow().recovery.is_command_valid(&rcmd) {
                            let _ = dispatch_core_command(&ui_loop, rcmd.command);
                        }
                    }
                }
                for rcmd in outcome.recovery_commands {
                    if driver_loop.borrow().recovery.is_command_valid(&rcmd) {
                        let _ = dispatch_core_command(&ui_loop, rcmd.command);
                    }
                }
                for cmd in outcome.commands {
                    let _ = dispatch_core_command(&ui_loop, cmd);
                }

                // 5. Retry any backpressured commands on pump turns and arm bounded timer (`P1-6`).
                if !ui_loop.pending_backpressure.borrow().is_empty() {
                    let _ = retry_backpressured_commands(&ui_loop);
                    arm_backpressure_retry_if_needed(&retry_loop, &ui_loop);
                }

                // 6. Arm single tail flush timer when buffered text exists (never pushed back per token).
                arm_tail_timer_if_needed(&driver_loop, &tail_loop, &ui_loop);

                if driver_loop.borrow().stopped {
                    break;
                }

                // 7. Yield briefly via timer (never RAF, so hidden windows keep draining) when
                //    overflow remains or channel already has queued frames (`F8`).
                if !overflow.is_empty() {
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
            let mut dirty = DirtyFlags::default();
            driver_loop
                .borrow_mut()
                .flush_all_streams(&ui_loop, &mut dirty);
            ui_loop.commit_dirty(&dirty);
        });
    });
}

fn arm_backpressure_retry_if_needed(
    retry_task: &Rc<RefCell<Option<Spawned<()>>>>,
    ui: &Rc<UiStore>,
) {
    if ui.pending_backpressure.borrow().is_empty() || retry_task.borrow().is_some() {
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
                if *ui_live.shutdown_closing.borrow() {
                    break;
                }
                let _ = retry_backpressured_commands(&ui_live);
                if ui_live.pending_backpressure.borrow().is_empty() {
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
