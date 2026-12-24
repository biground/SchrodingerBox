//! Event sequence tracking, gap detection, and domain-isolated single-flight `Lagged`
//! recovery protocol (`WO-200 §6.3`, `P1-4`, `F4`).
//!
//! Invariants:
//! - Duplicate, zero, or regressive sequence numbers are counted and rejected.
//! - Forward sequence jumps without an explicit `SubscriberFrame::Lagged` increment `gap`
//!   and NEVER blindly call `ack_resync()`.
//! - Every recovery command carries `(generation, target)` and is re-validated both before
//!   queueing and immediately before dispatch so a newer `Lagged` generation invalidates all
//!   stale recovery commands (`F4`).
//! - User thread switches mid-recovery immediately refresh the expected recovery target, and
//!   ONLY a snapshot matching the current target may lift active-thread isolation (`F4`).
//! - Snapshot errors, disconnections, or timeouts exit isolation cleanly with a visible error.

use workbench_core::command::{CoreEvent, EventSeqGuard, UiCommand};
use workbench_core::model::{DEFAULT_THREAD_SEARCH_PAGE_SIZE, DEFAULT_TRANSCRIPT_PAGE_SIZE};
use workbench_core::peer::RemoteThreadViewUpdate;

use crate::theme::UiPreferences;

use super::ingress::collect_local_hydration_ids;

/// Per-subscription bridge metrics required by `WO-200 §6.3`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct PumpMetrics {
    pub received: u64,
    pub accepted: u64,
    pub duplicate: u64,
    pub gap: u64,
    pub lagged: u64,
    pub isolated_during_recovery: u64,
    pub committed_chunks: u64,
    pub pending_bytes: usize,
    pub last_applied: u64,
    pub resync_generation: u64,
}

/// Outcome of inspecting an incoming event's sequence number.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SeqCheck {
    /// Strictly contiguous (or initial/post-ack baseline) sequence number.
    Accepted,
    /// Accepted, but jumped ahead of `expected_next` without an explicit `Lagged` frame.
    AcceptedWithGap { expected: u64, actual: u64 },
    /// Rejected because `seq == 0` or `seq <= last_received`.
    RejectedDuplicateOrOutOfOrder,
}

/// Wraps `EventSeqGuard` with forward-gap detection and separate received vs applied watermarks.
#[derive(Debug, Clone, Default)]
pub struct SequenceTracker {
    guard: EventSeqGuard,
    initialized: bool,
    expect_resync_baseline: bool,
    last_applied: u64,
}

impl SequenceTracker {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn last_received(&self) -> u64 {
        self.guard.last_applied_seq()
    }

    pub fn last_applied(&self) -> u64 {
        self.last_applied
    }

    /// Marks that `Lagged` + `ack_resync()` occurred so the next post-ack sequence jump
    /// re-establishes the contiguous baseline instead of falsely counting a new `gap` (`P1-4`).
    pub fn arm_post_lag_baseline(&mut self) {
        self.expect_resync_baseline = true;
    }

    /// Validates an incoming `seq` and updates received watermark + metrics.
    pub fn observe_incoming(&mut self, seq: u64, metrics: &mut PumpMetrics) -> SeqCheck {
        metrics.received = metrics.received.saturating_add(1);
        let prev = self.guard.last_applied_seq();
        if !self.guard.accept_seq(seq) {
            metrics.duplicate = metrics.duplicate.saturating_add(1);
            return SeqCheck::RejectedDuplicateOrOutOfOrder;
        }
        metrics.accepted = metrics.accepted.saturating_add(1);
        if !self.initialized {
            self.initialized = true;
            return SeqCheck::Accepted;
        }
        if self.expect_resync_baseline {
            self.expect_resync_baseline = false;
            return SeqCheck::Accepted;
        }
        let expected = prev.saturating_add(1);
        if seq > expected {
            metrics.gap = metrics.gap.saturating_add(1);
            SeqCheck::AcceptedWithGap {
                expected,
                actual: seq,
            }
        } else {
            SeqCheck::Accepted
        }
    }

    /// Advances the applied watermark once a frame or flushed stream chunk is actually committed
    /// into `WorkbenchStore`. Never called when an application returns `NeedsPageReload` (`P1-3`).
    pub fn mark_applied(&mut self, seq: u64, metrics: &mut PumpMetrics) {
        if seq > self.last_applied {
            self.last_applied = seq;
            metrics.last_applied = seq;
        }
    }
}

/// Identifies the logical recovery step owned by a [`RecoveryCommand`] (`F4`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RecoveryTarget {
    InitialSnapshot,
    PinnedHydration,
    LocalThread(String),
    RemoteThread { host_id: String, thread_id: String },
}

/// Generation-tagged recovery command validated before queueing and before dispatch (`F4`).
#[derive(Debug, Clone)]
pub struct RecoveryCommand {
    pub generation: u64,
    pub target: RecoveryTarget,
    pub command: UiCommand,
}

/// Active single-flight recovery stage following a `SubscriberFrame::Lagged` or forward gap.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RecoveryStage {
    Idle,
    AwaitingInitialState {
        generation: u64,
        missed_from_seq: Option<u64>,
    },
    AwaitingPinnedHydration {
        generation: u64,
        missed_from_seq: Option<u64>,
    },
    AwaitingActiveThreadReload {
        generation: u64,
        target_local_thread: Option<String>,
        target_remote: Option<(String, String, Option<String>)>,
    },
}

/// Deterministic domain-isolated single-flight recovery coordinator (`WO-200 §6.3`, `P1-4`, `F4`).
#[derive(Debug, Clone)]
pub struct RecoveryCoordinator {
    pub generation: u64,
    pub stage: RecoveryStage,
    pub last_missed_from_seq: Option<u64>,
    pub last_error: Option<String>,
    /// True while global workspace/thread snapshot is stale and incremental mutations for
    /// transcript/sidebar domains must be isolated until `InitialStateLoaded` arrives.
    initial_domain_isolated: bool,
    /// Active thread whose tail transcript is isolated until `ThreadSelected` / `RemoteThreadOpened`.
    isolated_local_thread: Option<String>,
    isolated_remote_thread: Option<(String, String)>,
    pending_local_thread: Option<String>,
    pending_remote_thread: Option<(String, String, Option<String>)>,
}

impl Default for RecoveryCoordinator {
    fn default() -> Self {
        Self {
            generation: 0,
            stage: RecoveryStage::Idle,
            last_missed_from_seq: None,
            last_error: None,
            initial_domain_isolated: false,
            isolated_local_thread: None,
            isolated_remote_thread: None,
            pending_local_thread: None,
            pending_remote_thread: None,
        }
    }
}

impl RecoveryCoordinator {
    pub fn is_recovering(&self) -> bool {
        !matches!(self.stage, RecoveryStage::Idle)
    }

    pub fn current_generation(&self) -> u64 {
        self.generation
    }

    /// Validates that `cmd` still matches the active recovery `generation` and `stage` (`F4`).
    pub fn is_command_valid(&self, cmd: &RecoveryCommand) -> bool {
        if cmd.generation != self.generation {
            return false;
        }
        match (&self.stage, &cmd.target) {
            (
                RecoveryStage::AwaitingInitialState { generation, .. },
                RecoveryTarget::InitialSnapshot,
            ) => *generation == cmd.generation,
            (
                RecoveryStage::AwaitingPinnedHydration { generation, .. },
                RecoveryTarget::PinnedHydration,
            ) => *generation == cmd.generation,
            (
                RecoveryStage::AwaitingActiveThreadReload {
                    generation,
                    target_local_thread,
                    ..
                },
                RecoveryTarget::LocalThread(tid),
            ) => {
                *generation == cmd.generation
                    && target_local_thread.as_deref() == Some(tid.as_str())
            }
            (
                RecoveryStage::AwaitingActiveThreadReload {
                    generation,
                    target_remote,
                    ..
                },
                RecoveryTarget::RemoteThread { host_id, thread_id },
            ) => {
                *generation == cmd.generation
                    && target_remote
                        .as_ref()
                        .is_some_and(|(h, t, _)| h == host_id && t == thread_id)
            }
            _ => false,
        }
    }

    /// Immediately updates the recovery reload target when the user switches sessions mid-recovery (`F4`).
    pub fn update_user_target(
        &mut self,
        local_thread: Option<String>,
        remote_thread: Option<(String, String, Option<String>)>,
    ) {
        if !self.is_recovering() {
            return;
        }
        self.pending_local_thread = local_thread.clone();
        self.pending_remote_thread = remote_thread.clone();
        self.isolated_local_thread = local_thread.clone();
        self.isolated_remote_thread = remote_thread
            .as_ref()
            .map(|(h, t, _)| (h.clone(), t.clone()));
        if let RecoveryStage::AwaitingActiveThreadReload {
            target_local_thread,
            target_remote,
            ..
        } = &mut self.stage
        {
            *target_local_thread = local_thread;
            *target_remote = remote_thread;
        }
    }

    /// Returns `true` when `event` is an incremental delta/update targeting a domain that has
    /// not yet received its authoritative post-lag snapshot (`P1-4`).
    pub fn should_isolate_event(&self, event: &CoreEvent) -> bool {
        if !self.is_recovering() {
            return false;
        }
        match event {
            // Authoritative snapshots and lifecycle control always pass through.
            CoreEvent::InitialStateLoaded(_)
            | CoreEvent::PinnedThreadsHydrated { .. }
            | CoreEvent::ThreadSelected { .. }
            | CoreEvent::ThreadCreated { .. }
            | CoreEvent::ThreadTailPageLoaded { .. }
            | CoreEvent::RemoteThreadOpened { .. }
            | CoreEvent::RemoteThreadResynced { .. }
            | CoreEvent::RemoteThreadClosed { .. }
            | CoreEvent::Error { .. }
            | CoreEvent::ShutdownComplete => false,

            // Incremental transcript deltas on isolated local threads are blocked until reload.
            CoreEvent::StreamTextDelta { thread_id, .. }
            | CoreEvent::ReasoningDelta { thread_id, .. }
            | CoreEvent::ToolOutputDelta { thread_id, .. }
            | CoreEvent::TranscriptItemAppended { thread_id, .. }
            | CoreEvent::TranscriptItemUpserted { thread_id, .. } => {
                self.initial_domain_isolated
                    || self.isolated_local_thread.as_deref() == Some(thread_id.as_str())
            }

            // Incremental remote thread deltas on isolated remote target are blocked until resync.
            CoreEvent::RemoteThreadUpdated {
                host_id,
                thread_id,
                update,
                ..
            } => {
                let is_delta = matches!(
                    update,
                    RemoteThreadViewUpdate::StreamTextDelta { .. }
                        | RemoteThreadViewUpdate::ReasoningDelta { .. }
                        | RemoteThreadViewUpdate::ToolOutputDelta { .. }
                        | RemoteThreadViewUpdate::TranscriptItemAppended { .. }
                        | RemoteThreadViewUpdate::TranscriptItemUpserted { .. }
                );
                is_delta
                    && (self.initial_domain_isolated
                        || self
                            .isolated_remote_thread
                            .as_ref()
                            .is_some_and(|(h, t)| h == host_id && t == thread_id))
            }

            // While awaiting initial snapshot, isolate non-authoritative incremental thread updates.
            CoreEvent::ThreadStateUpdated { .. }
            | CoreEvent::TurnMetricsUpdated { .. }
            | CoreEvent::TurnChangesUpdated { .. } => self.initial_domain_isolated,

            // Ephemeral / orthogonal events pass through independently.
            _ => false,
        }
    }

    /// Starts a new recovery generation after a genuine `SubscriberFrame::Lagged` (or gap).
    ///
    /// Returns the generation-tagged `LoadInitialState` command to send strictly **after** `ack_resync()`.
    pub fn begin_resync(
        &mut self,
        missed_from_seq: Option<u64>,
        active_local_thread: Option<String>,
        active_remote_thread: Option<(String, String, Option<String>)>,
        metrics: &mut PumpMetrics,
    ) -> RecoveryCommand {
        self.generation = self.generation.saturating_add(1);
        metrics.resync_generation = self.generation;
        self.last_missed_from_seq = missed_from_seq;
        self.last_error = None;
        self.initial_domain_isolated = true;
        self.isolated_local_thread = active_local_thread.clone();
        self.isolated_remote_thread = active_remote_thread
            .as_ref()
            .map(|(h, t, _)| (h.clone(), t.clone()));
        self.pending_local_thread = active_local_thread;
        self.pending_remote_thread = active_remote_thread;
        self.stage = RecoveryStage::AwaitingInitialState {
            generation: self.generation,
            missed_from_seq,
        };
        RecoveryCommand {
            generation: self.generation,
            target: RecoveryTarget::InitialSnapshot,
            command: UiCommand::LoadInitialState {
                thread_page_size: DEFAULT_THREAD_SEARCH_PAGE_SIZE,
            },
        }
    }

    /// Advances single-flight recovery once `CoreEvent::InitialStateLoaded` arrives for the
    /// active `generation`.
    pub fn on_initial_state_loaded(
        &mut self,
        expected_generation: u64,
        prefs: &UiPreferences,
    ) -> Option<RecoveryCommand> {
        let RecoveryStage::AwaitingInitialState {
            generation,
            missed_from_seq,
        } = self.stage
        else {
            return None;
        };
        if generation != expected_generation || generation != self.generation {
            return None;
        }
        self.initial_domain_isolated = false;
        let hydrate_ids = collect_local_hydration_ids(prefs);
        if !hydrate_ids.is_empty() {
            self.stage = RecoveryStage::AwaitingPinnedHydration {
                generation,
                missed_from_seq,
            };
            return Some(RecoveryCommand {
                generation,
                target: RecoveryTarget::PinnedHydration,
                command: UiCommand::HydratePinnedThreads {
                    thread_ids: hydrate_ids,
                },
            });
        }
        self.advance_to_active_thread_reload(generation)
    }

    /// Advances single-flight recovery once `CoreEvent::PinnedThreadsHydrated` arrives for the
    /// active `generation`.
    pub fn on_pinned_threads_hydrated(
        &mut self,
        expected_generation: u64,
    ) -> Option<RecoveryCommand> {
        let RecoveryStage::AwaitingPinnedHydration { generation, .. } = self.stage else {
            return None;
        };
        if generation != expected_generation || generation != self.generation {
            return None;
        }
        self.advance_to_active_thread_reload(generation)
    }

    fn advance_to_active_thread_reload(&mut self, generation: u64) -> Option<RecoveryCommand> {
        if let Some((host_id, thread_id, shared_ws)) = self.pending_remote_thread.clone() {
            self.stage = RecoveryStage::AwaitingActiveThreadReload {
                generation,
                target_local_thread: None,
                target_remote: Some((host_id.clone(), thread_id.clone(), shared_ws.clone())),
            };
            return Some(RecoveryCommand {
                generation,
                target: RecoveryTarget::RemoteThread {
                    host_id: host_id.clone(),
                    thread_id: thread_id.clone(),
                },
                command: UiCommand::OpenRemoteThread {
                    host_id,
                    thread_id,
                    shared_workspace_id: shared_ws,
                    tail_limit: DEFAULT_TRANSCRIPT_PAGE_SIZE,
                    stream_queue_capacity: None,
                },
            });
        }
        if let Some(thread_id) = self.pending_local_thread.clone() {
            self.stage = RecoveryStage::AwaitingActiveThreadReload {
                generation,
                target_local_thread: Some(thread_id.clone()),
                target_remote: None,
            };
            return Some(RecoveryCommand {
                generation,
                target: RecoveryTarget::LocalThread(thread_id.clone()),
                command: UiCommand::SelectThread {
                    thread_id,
                    tail_limit: DEFAULT_TRANSCRIPT_PAGE_SIZE,
                },
            });
        }
        self.finish_recovery();
        None
    }

    /// Marks active-thread tail reload complete strictly when `ThreadSelected` / `RemoteThreadOpened`
    /// matches the **current** expected target (`F4`: an outdated snapshot for an old target can
    /// never prematurely lift isolation after the user switched targets).
    pub fn on_active_thread_reloaded(
        &mut self,
        expected_generation: u64,
        local_id: Option<&str>,
        remote: Option<(&str, &str)>,
    ) -> bool {
        let RecoveryStage::AwaitingActiveThreadReload {
            generation,
            target_local_thread,
            target_remote,
        } = &self.stage
        else {
            return false;
        };
        if *generation != expected_generation || *generation != self.generation {
            return false;
        }
        let exact_match = match (target_local_thread.as_deref(), target_remote.as_ref()) {
            (Some(expected_local), None) => local_id == Some(expected_local),
            (None, Some((h, t, _))) => remote == Some((h.as_str(), t.as_str())),
            (None, None) => true,
            (Some(expected_local), Some((h, t, _))) => {
                local_id == Some(expected_local) || remote == Some((h.as_str(), t.as_str()))
            }
        };
        if exact_match {
            self.finish_recovery();
            true
        } else {
            false
        }
    }

    /// Exits isolation on snapshot/hydration/reload failure or disconnect with a visible error (`F4`).
    pub fn on_recovery_failure(&mut self, operation: &str, message: &str) -> Option<String> {
        if !self.is_recovering() {
            return None;
        }
        let is_recovery_op = matches!(
            operation,
            "LoadInitialState"
                | "HydratePinnedThreads"
                | "SelectThread"
                | "SelectThreadAtSeq"
                | "OpenRemoteThread"
                | "RecoveryTimeout"
                | "CoreDisconnected"
        );
        if !is_recovery_op {
            return None;
        }
        let err = format!("同步恢复失败（{operation}）：{message}");
        self.last_error = Some(err.clone());
        self.finish_recovery();
        Some(err)
    }

    fn finish_recovery(&mut self) {
        self.stage = RecoveryStage::Idle;
        self.initial_domain_isolated = false;
        self.isolated_local_thread = None;
        self.isolated_remote_thread = None;
        self.pending_local_thread = None;
        self.pending_remote_thread = None;
    }
}
