//! Single-consumer 60 tok/s event pump and native tray event pump (`WO-200 §6.2–§6.3`).
//!
//! - Sleeps strictly on `rx.recv_async().await` when idle (zero polling, zero idle redraw).
//! - Drains bounded batches (up to `PUMP_MAX_BATCH_FRAMES = 128` frames or `2 ms` budget),
//!   preserving overflow frames in a local front-fed FIFO and yielding via a short `timer`.
//! - Lazily binds remote stream scope on `RemoteThreadOpened` or incoming remote deltas (`P1-2`).
//! - Only advances `last_applied` / `committed_chunks` when a flush returns
//!   [`StreamFlushOutcome::Applied`] (`P1-3`).
//! - Isolates post-lag/post-gap incremental deltas by domain until authoritative snapshots
//!   arrive, and preserves `overflow` frames across `ack_resync()` (`P1-4`).
//! - Registers a synchronous flush hook for graceful exit (`P1-5`) and schedules bounded
//!   backpressure retries (`P1-6`).
//! - Pumps live [`TrayCommand`] events from `tray_rx`, reopening `workbench_open` on restore (`P1-1`).

use std::cell::RefCell;
use std::collections::VecDeque;
use std::rc::Rc;
use std::time::{Duration, Instant};

use nsh_core::prelude::*;
use workbench_core::command::{CoreEvent, SequencedEvent, UiCommand};
use workbench_core::control::{EventSubscription, SubscriberFrame};
use workbench_core::peer::RemoteThreadViewUpdate;
use workbench_core::process::LifecycleMode;

use crate::contracts::{RenderLatencySample, UiIntent, record_render_latency};
use crate::store::{DirtyFlags, UiStore};
use crate::window::{TrayCommand, sync_nsh_tray};

use super::dispatch::{dispatch_core_command, handle_intent, retry_backpressured_commands};
use super::ingress::{CoreIngress, build_startup_commands};
use super::recovery::{RecoveryCoordinator, SeqCheck, SequenceTracker};
use super::reducer::{
    EffectRequest, StreamFlushOutcome, apply_local_stream_flush, apply_remote_stream_flush,
    apply_ui_effect_immediate, reduce,
};
use super::stream::{LocalStreamCoalescer, RemoteStreamBatchState, StreamDeltaKind};

/// Maximum frames processed per single pump turn before yielding to the NSH engine.
pub const PUMP_MAX_BATCH_FRAMES: usize = 128;
/// Initial soft time budget per pump turn (~2 ms per `WO-200 §6.2`).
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

    /// Processes a batch of incoming [`SubscriberFrame`] items in strict FIFO order.
    pub fn process_frames(
        &mut self,
        ui: &UiStore,
        frames: Vec<SubscriberFrame<SequencedEvent>>,
        now_ms: u64,
    ) -> PumpStepOutcome {
        let mut dirty = DirtyFlags::default();
        let mut effects = Vec::new();
        let mut outcome = PumpStepOutcome::default();
        let enqueued_at = Instant::now();

        for frame in frames {
            if self.stopped {
                break;
            }
            match frame {
                SubscriberFrame::Lagged { missed_from_seq } => {
                    // 1. Flush all already-received buffered deltas BEFORE entering recovery.
                    self.flush_all_streams(ui, &mut dirty);
                    if let Some(rem_flush) = self.remote_stream.clear() {
                        self.commit_remote_flushes(ui, vec![rem_flush], enqueued_at, &mut dirty);
                    }

                    // 2. Arm post-lag sequence baseline so the first post-ack frame does not
                    //    falsely increment `gap` (`P1-4`).
                    self.tracker.arm_post_lag_baseline();
                    {
                        let mut metrics = ui.metrics.borrow_mut();
                        metrics.lagged = metrics.lagged.saturating_add(1);
                        metrics.pending_bytes = 0;
                    }

                    // 3. Capture active local/remote target for post-ack single-flight reload.
                    let (active_local, active_remote) = active_reload_targets(ui);
                    let cmd = {
                        let mut metrics = ui.metrics.borrow_mut();
                        self.recovery.begin_resync(
                            Some(missed_from_seq),
                            active_local,
                            active_remote,
                            &mut metrics,
                        )
                    };
                    outcome.needs_ack_resync = true;
                    outcome.post_ack_commands.push(cmd);
                    dirty.app = true;
                }
                SubscriberFrame::Event(seq_event) => {
                    let seq = seq_event.seq;
                    let check = {
                        let mut metrics = ui.metrics.borrow_mut();
                        self.tracker.observe_incoming(seq, &mut metrics)
                    };
                    match check {
                        SeqCheck::RejectedDuplicateOrOutOfOrder => continue,
                        SeqCheck::Accepted => {}
                        SeqCheck::AcceptedWithGap { .. } => {
                            // Forward gap without explicit Lagged: flush prefix and start recovery
                            // WITHOUT calling `ack_resync()` (`WO-200 §6.3`).
                            self.flush_all_streams(ui, &mut dirty);
                            if !self.recovery.is_recovering() {
                                let (active_local, active_remote) = active_reload_targets(ui);
                                let cmd = {
                                    let mut metrics = ui.metrics.borrow_mut();
                                    self.recovery.begin_resync(
                                        None,
                                        active_local,
                                        active_remote,
                                        &mut metrics,
                                    )
                                };
                                outcome.commands.push(cmd);
                            }
                        }
                    }

                    // P1-4: isolate incremental deltas targeting domains awaiting authoritative
                    // post-lag snapshots so they never stack onto stale baselines.
                    if self.recovery.should_isolate_event(&seq_event.event) {
                        let mut metrics = ui.metrics.borrow_mut();
                        metrics.isolated_during_recovery =
                            metrics.isolated_during_recovery.saturating_add(1);
                        continue;
                    }

                    self.apply_sequenced_event(
                        ui,
                        seq,
                        seq_event.event,
                        now_ms,
                        enqueued_at,
                        &mut dirty,
                        &mut effects,
                        &mut outcome,
                    );
                }
            }
        }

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
                        self.commit_remote_flushes(ui, vec![prev], enqueued_at, &mut late_dirty);
                        ui.commit_dirty(&late_dirty);
                    }
                }
                EffectRequest::ClearRemoteStreamScope => {
                    if let Some(prev) = self.remote_stream.clear() {
                        let mut late_dirty = DirtyFlags::default();
                        self.commit_remote_flushes(ui, vec![prev], enqueued_at, &mut late_dirty);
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
        enqueued_at: Instant,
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
                self.flush_remote_stream(ui, dirty);
                let flushes = self.local_stream.push_delta(
                    seq,
                    &thread_id,
                    &item_id,
                    StreamDeltaKind::AssistantText,
                    &delta,
                    now_ms,
                );
                self.commit_local_flushes(ui, flushes, enqueued_at, dirty);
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
                self.flush_remote_stream(ui, dirty);
                let kind = if is_summary {
                    StreamDeltaKind::ReasoningSummary
                } else {
                    StreamDeltaKind::ReasoningDetail
                };
                let flushes = self
                    .local_stream
                    .push_delta(seq, &thread_id, &item_id, kind, &delta, now_ms);
                self.commit_local_flushes(ui, flushes, enqueued_at, dirty);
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
                self.flush_remote_stream(ui, dirty);
                let flushes = self.local_stream.push_delta(
                    seq,
                    &thread_id,
                    &item_id,
                    StreamDeltaKind::ToolOutput,
                    &delta,
                    now_ms,
                );
                self.commit_local_flushes(ui, flushes, enqueued_at, dirty);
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
                self.flush_local_stream(ui, dirty);
                // P1-2: push_delta lazily binds/switches `(host_id, thread_id)` so same-batch
                // `RemoteThreadOpened + Delta` is never dropped.
                let flushes = self.remote_stream.push_delta(
                    seq,
                    &host_id,
                    &thread_id,
                    &item_id,
                    StreamDeltaKind::AssistantText,
                    &delta,
                    now_ms,
                );
                self.commit_remote_flushes(ui, flushes, enqueued_at, dirty);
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
                self.flush_local_stream(ui, dirty);
                let kind = if is_summary {
                    StreamDeltaKind::ReasoningSummary
                } else {
                    StreamDeltaKind::ReasoningDetail
                };
                let flushes = self
                    .remote_stream
                    .push_delta(seq, &host_id, &thread_id, &item_id, kind, &delta, now_ms);
                self.commit_remote_flushes(ui, flushes, enqueued_at, dirty);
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
                self.flush_local_stream(ui, dirty);
                let flushes = self.remote_stream.push_delta(
                    seq,
                    &host_id,
                    &thread_id,
                    &item_id,
                    StreamDeltaKind::ToolOutput,
                    &delta,
                    now_ms,
                );
                self.commit_remote_flushes(ui, flushes, enqueued_at, dirty);
            }
            other => {
                // Any non-delta event flushes all buffered text BEFORE applying (`WO-200 §6.2`).
                self.flush_all_streams(ui, dirty);
                // P1-2: bind remote scope immediately in-band on `RemoteThreadOpened` so any
                // subsequent delta in the exact same pump batch sees the bound scope at once.
                let opened_remote_scope = match &other {
                    CoreEvent::RemoteThreadOpened {
                        host_id, thread, ..
                    } => Some((host_id.clone(), thread.thread_id.clone())),
                    _ => None,
                };
                // P1-R2-1 & P2-10: capture authoritative snapshot markers BEFORE `reduce` so we
                // advance `self.recovery` synchronously on THIS frame with THIS frame's generation.
                // That guarantees same-batch deltas arriving immediately after a snapshot are NEVER
                // dropped by stale isolation flags, and a later same-batch `Lagged` cannot be
                // mis-advanced by an earlier snapshot.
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
                    _ => None,
                };
                reduce(ui, other, dirty, effects);
                if let Some((host_id, thread_id)) = opened_remote_scope
                    && let Some(prev) = self.remote_stream.bind_scope(host_id, thread_id)
                {
                    self.commit_remote_flushes(ui, vec![prev], enqueued_at, dirty);
                }
                if let Some(advance) = recovery_advance {
                    let frame_gen = self.recovery.current_generation();
                    match advance {
                        InBandRecoveryAdvance::InitialState => {
                            let prefs_snapshot = ui.preferences.get_untracked();
                            if let Some(cmd) = self
                                .recovery
                                .on_initial_state_loaded(frame_gen, &prefs_snapshot)
                            {
                                outcome.commands.push(cmd);
                            }
                        }
                        InBandRecoveryAdvance::PinnedHydrated => {
                            if let Some(cmd) = self.recovery.on_pinned_threads_hydrated(frame_gen) {
                                outcome.commands.push(cmd);
                            }
                        }
                        InBandRecoveryAdvance::ActiveThread { local_id, remote } => {
                            let remote_ref = remote.as_ref().map(|(h, t)| (h.as_str(), t.as_str()));
                            self.recovery.on_active_thread_reloaded(
                                frame_gen,
                                local_id.as_deref(),
                                remote_ref,
                            );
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
        enqueued_at: Instant,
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
                        seq: flush.max_seq,
                        enqueued_at,
                        reduced_at,
                        presented_at: None,
                        merged_chunks: flush.merged_chunks,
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
        enqueued_at: Instant,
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
                        seq: flush.max_seq,
                        enqueued_at,
                        reduced_at,
                        presented_at: None,
                        merged_chunks: flush.merged_chunks,
                    });
                }
                StreamFlushOutcome::NeedsPageReload { .. } => {
                    // P1-3: non-resident remote view was NOT applied; do NOT advance applied watermark.
                }
            }
        }
    }

    fn flush_local_stream(&mut self, ui: &UiStore, dirty: &mut DirtyFlags) {
        if let Some(flush) = self.local_stream.flush_now()
            && matches!(
                apply_local_stream_flush(ui, &flush, dirty),
                StreamFlushOutcome::Applied
            )
        {
            let mut metrics = ui.metrics.borrow_mut();
            metrics.committed_chunks = metrics.committed_chunks.saturating_add(1);
            self.tracker.mark_applied(flush.max_seq, &mut metrics);
        }
    }

    fn flush_remote_stream(&mut self, ui: &UiStore, dirty: &mut DirtyFlags) {
        if let Some(flush) = self.remote_stream.flush_now()
            && matches!(
                apply_remote_stream_flush(ui, &flush, dirty),
                StreamFlushOutcome::Applied
            )
        {
            let mut metrics = ui.metrics.borrow_mut();
            metrics.committed_chunks = metrics.committed_chunks.saturating_add(1);
            self.tracker.mark_applied(flush.max_seq, &mut metrics);
        }
    }

    /// Forces immediate flush of both local and remote stream buffers into `UiStore`.
    pub fn flush_all_streams(&mut self, ui: &UiStore, dirty: &mut DirtyFlags) {
        self.flush_local_stream(ui, dirty);
        self.flush_remote_stream(ui, dirty);
    }

    /// Polls time-bounded 16 ms flush for tail deltas and commits any ready flush in one `batch`.
    pub fn poll_tail_flush(&mut self, ui: &UiStore, now_ms: u64) -> bool {
        let mut dirty = DirtyFlags::default();
        let mut flushed = false;
        if let Some(local) = self.local_stream.poll_flush(now_ms) {
            if matches!(
                apply_local_stream_flush(ui, &local, &mut dirty),
                StreamFlushOutcome::Applied
            ) {
                let mut metrics = ui.metrics.borrow_mut();
                metrics.committed_chunks = metrics.committed_chunks.saturating_add(1);
                self.tracker.mark_applied(local.max_seq, &mut metrics);
                flushed = true;
            } else {
                flushed = !dirty.is_empty();
            }
        }
        if let Some(remote) = self.remote_stream.poll_flush(now_ms) {
            if matches!(
                apply_remote_stream_flush(ui, &remote, &mut dirty),
                StreamFlushOutcome::Applied
            ) {
                let mut metrics = ui.metrics.borrow_mut();
                metrics.committed_chunks = metrics.committed_chunks.saturating_add(1);
                self.tracker.mark_applied(remote.max_seq, &mut metrics);
                flushed = true;
            } else {
                flushed |= !dirty.is_empty();
            }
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

/// Commands and resync actions emitted by one [`PumpDriver::process_frames`] step.
#[derive(Debug, Default)]
pub struct PumpStepOutcome {
    pub needs_ack_resync: bool,
    pub post_ack_commands: Vec<UiCommand>,
    pub commands: Vec<UiCommand>,
}

/// Installs the live [`CoreIngress`] startup handshake and spawns the single-consumer
/// NSH async event pump under the current owner (`WO-200 §6.2`).
pub fn install_core_pump(ingress: CoreIngress, ui: Rc<UiStore>) {
    let prefs = ui.preferences.get_untracked();
    for cmd in build_startup_commands(&prefs) {
        let _ = dispatch_core_command(&ui, cmd);
    }
    spawn_event_pump(ingress.events, ui);
}

/// Spawns the zero-idle-redraw NSH event pump consuming `rx` on the engine thread.
pub fn spawn_event_pump(rx: EventSubscription<SequencedEvent>, ui: Rc<UiStore>) {
    let driver = Rc::new(RefCell::new(PumpDriver::new()));
    let tail_task: Rc<RefCell<Option<Spawned<()>>>> = Rc::new(RefCell::new(None));
    let retry_task: Rc<RefCell<Option<Spawned<()>>>> = Rc::new(RefCell::new(None));

    // Register synchronous flush hook on UiStore so graceful exit can drain buffered text (`P1-5`).
    {
        let drv_flush = Rc::clone(&driver);
        let ui_flush = Rc::clone(&ui);
        *ui.pump_flush_hook.borrow_mut() = Some(Rc::new(move || {
            let mut dirty = DirtyFlags::default();
            drv_flush
                .borrow_mut()
                .flush_all_streams(&ui_flush, &mut dirty);
            ui_flush.commit_dirty(&dirty);
        }));
    }

    // Register backpressure retry hook so `dispatch_core_command` arms the bounded retry timer
    // immediately even when no Core events arrive (`P1-6`).
    {
        let retry_hook = Rc::clone(&retry_task);
        let ui_hook = Rc::clone(&ui);
        *ui.backpressure_retry_hook.borrow_mut() = Some(Rc::new(move || {
            arm_backpressure_retry_if_needed(&retry_hook, &ui_hook);
        }));
    }

    let driver_loop = Rc::clone(&driver);
    let tail_loop = Rc::clone(&tail_task);
    let retry_loop = Rc::clone(&retry_task);
    let ui_loop = Rc::clone(&ui);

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
                    None => break,
                }
            };

            // 2. Drain up to `PUMP_MAX_BATCH_FRAMES` frames or ~2 ms budget.
            let turn_start = Instant::now();
            let mut batch_frames = Vec::with_capacity(32);
            batch_frames.push(first);

            while batch_frames.len() < PUMP_MAX_BATCH_FRAMES
                && turn_start.elapsed() < PUMP_BATCH_BUDGET
            {
                if let Some(front) = overflow.pop_front() {
                    batch_frames.push(front);
                } else if let Some(next) = rx.try_recv() {
                    batch_frames.push(next);
                } else {
                    break;
                }
            }

            let hit_budget = batch_frames.len() >= PUMP_MAX_BATCH_FRAMES
                || turn_start.elapsed() >= PUMP_BATCH_BUDGET;
            if hit_budget && let Some(extra) = rx.try_recv() {
                overflow.push_back(extra);
            }

            // 3. Process batch under short RefCell borrow and commit in one reactive `batch`.
            let outcome = {
                let mut drv = driver_loop.borrow_mut();
                let now_ms = drv.now_ms();
                drv.process_frames(&ui_loop, batch_frames, now_ms)
            };

            // 4. Execute `ack_resync()` strictly BEFORE post-ack recovery commands (`WO-200 §6.3`).
            //    Preserve already-pulled `overflow` frames for ordered dedup/isolation (`P1-4`).
            if outcome.needs_ack_resync {
                rx.ack_resync();
                for cmd in outcome.post_ack_commands {
                    let _ = dispatch_core_command(&ui_loop, cmd);
                }
            }
            for cmd in outcome.commands {
                let _ = dispatch_core_command(&ui_loop, cmd);
            }

            // 5. Retry any backpressured commands on pump turns and arm a bounded one-shot retry
            //    timer if queue remains non-empty (`P1-6`).
            if !ui_loop.pending_backpressure.borrow().is_empty() {
                let _ = retry_backpressured_commands(&ui_loop);
                arm_backpressure_retry_if_needed(&retry_loop, &ui_loop);
            }

            // 6. Arm single tail flush timer when buffered text exists (never pushed back per token).
            arm_tail_timer_if_needed(&driver_loop, &tail_loop, &ui_loop);

            if driver_loop.borrow().stopped {
                break;
            }

            // 7. Yield briefly if overflow remains so engine can commit & present frames.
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
        let mut dirty = DirtyFlags::default();
        driver_loop
            .borrow_mut()
            .flush_all_streams(&ui_loop, &mut dirty);
        ui_loop.commit_dirty(&dirty);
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
    let ui_c = Rc::clone(ui);
    let spawned = spawn(async move {
        loop {
            timer(BACKPRESSURE_RETRY_DELAY).await;
            if *ui_c.shutdown_closing.borrow() {
                break;
            }
            let _ = retry_backpressured_commands(&ui_c);
            if ui_c.pending_backpressure.borrow().is_empty() {
                break;
            }
        }
        let _ = slot_c.borrow_mut().take();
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
    let ui_c = Rc::clone(ui);

    let spawned = spawn(async move {
        let mut wait_ms = delay_ms;
        loop {
            timer(Duration::from_millis(wait_ms)).await;
            let next_wait = {
                let mut drv = drv_c.borrow_mut();
                if drv.stopped || drv.tail_timer_generation != generation {
                    None
                } else {
                    let now_ms = drv.now_ms();
                    let _ = drv.poll_tail_flush(&ui_c, now_ms);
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
    });

    *tail_task.borrow_mut() = Some(spawned);
}

/// Spawns the live system tray command consumer (`R-204` note 1 & `P1-1`).
///
/// Consumes `TrayCommand` from `tray_rx` via `recv_async().await` (zero polling) and routes:
/// - `OpenWorkbench`: sets `workbench_open = true`, `main_window_hidden = false`, focuses the
///   workbench window (reopening it cleanly if it was closed in `BackgroundHost` mode), and
///   refreshes the tray tooltip;
/// - `ToggleBackgroundHostMode`: dispatches `UiIntent::ToggleBackgroundMode` and resyncs tray;
/// - `QuitCompletely`: dispatches `UiIntent::ExplicitQuit`.
pub fn spawn_tray_pump(
    tray_rx: flume::Receiver<TrayCommand>,
    tray_tx: flume::Sender<TrayCommand>,
    ui: Rc<UiStore>,
    on_restore_workbench: Rc<dyn Fn()>,
) {
    spawn(async move {
        while let Ok(cmd) = tray_rx.recv_async().await {
            match cmd {
                TrayCommand::OpenWorkbench => {
                    batch(|| {
                        ui.signals.main_window_hidden.set(false);
                        ui.signals.workbench_open.set(true);
                    });
                    on_restore_workbench();
                    let mode = if ui.signals.background_host_mode.get_untracked() {
                        LifecycleMode::BackgroundHost
                    } else {
                        LifecycleMode::DesktopCoupled
                    };
                    sync_nsh_tray(mode, false, tray_tx.clone());
                }
                TrayCommand::ToggleBackgroundHostMode => {
                    handle_intent(&ui, UiIntent::ToggleBackgroundMode);
                }
                TrayCommand::QuitCompletely => {
                    handle_intent(&ui, UiIntent::ExplicitQuit);
                    break;
                }
            }
        }
    });
}
