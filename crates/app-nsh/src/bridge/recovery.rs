//! Event sequence tracking, gap detection, and single-flight `Lagged` recovery protocol
//! (`WO-200 §6.3`).
//!
//! Invariants:
//! - Duplicate, zero, or regressive sequence numbers are counted and rejected.
//! - Forward sequence jumps without an explicit `SubscriberFrame::Lagged` increment `gap`
//!   and NEVER blindly call `ack_resync()` (which would discard buffered valid frames).
//! - On genuine `Lagged { missed_from_seq }`, pending buffered text is flushed first,
//!   `ack_resync()` is invoked exactly once, and single-flight recovery commands are issued
//!   in strict order: `LoadInitialState` -> `HydratePinnedThreads` -> active thread tail reload.

use workbench_core::command::{EventSeqGuard, UiCommand};
use workbench_core::model::{DEFAULT_THREAD_SEARCH_PAGE_SIZE, DEFAULT_TRANSCRIPT_PAGE_SIZE};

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
    pub committed_chunks: u64,
    pub pending_bytes: usize,
    pub last_applied: u64,
    pub resync_generation: u64,
}

/// Outcome of inspecting an incoming event's sequence number.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SeqCheck {
    /// Strictly contiguous (or initial baseline) sequence number.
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

    /// Advances the applied watermark once a frame or flushed stream chunk is committed to `WorkbenchStore`.
    pub fn mark_applied(&mut self, seq: u64, metrics: &mut PumpMetrics) {
        if seq > self.last_applied {
            self.last_applied = seq;
            metrics.last_applied = seq;
        }
    }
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

/// Deterministic single-flight recovery coordinator (`WO-200 §6.3`).
#[derive(Debug, Clone)]
pub struct RecoveryCoordinator {
    pub generation: u64,
    pub stage: RecoveryStage,
    pub last_missed_from_seq: Option<u64>,
    pending_local_thread: Option<String>,
    pending_remote_thread: Option<(String, String, Option<String>)>,
}

impl Default for RecoveryCoordinator {
    fn default() -> Self {
        Self {
            generation: 0,
            stage: RecoveryStage::Idle,
            last_missed_from_seq: None,
            pending_local_thread: None,
            pending_remote_thread: None,
        }
    }
}

impl RecoveryCoordinator {
    pub fn is_recovering(&self) -> bool {
        !matches!(self.stage, RecoveryStage::Idle)
    }

    /// Starts a new recovery generation after a genuine `SubscriberFrame::Lagged` (or gap).
    ///
    /// Returns the first command (`LoadInitialState`) to send strictly **after** `ack_resync()`.
    pub fn begin_resync(
        &mut self,
        missed_from_seq: Option<u64>,
        active_local_thread: Option<String>,
        active_remote_thread: Option<(String, String, Option<String>)>,
        metrics: &mut PumpMetrics,
    ) -> UiCommand {
        self.generation = self.generation.saturating_add(1);
        metrics.resync_generation = self.generation;
        self.last_missed_from_seq = missed_from_seq;
        self.pending_local_thread = active_local_thread;
        self.pending_remote_thread = active_remote_thread;
        self.stage = RecoveryStage::AwaitingInitialState {
            generation: self.generation,
            missed_from_seq,
        };
        UiCommand::LoadInitialState {
            thread_page_size: DEFAULT_THREAD_SEARCH_PAGE_SIZE,
        }
    }

    /// Advances single-flight recovery once `CoreEvent::InitialStateLoaded` arrives.
    pub fn on_initial_state_loaded(&mut self, prefs: &UiPreferences) -> Option<UiCommand> {
        let RecoveryStage::AwaitingInitialState {
            generation,
            missed_from_seq,
        } = self.stage
        else {
            return None;
        };
        let hydrate_ids = collect_local_hydration_ids(prefs);
        if !hydrate_ids.is_empty() {
            self.stage = RecoveryStage::AwaitingPinnedHydration {
                generation,
                missed_from_seq,
            };
            return Some(UiCommand::HydratePinnedThreads {
                thread_ids: hydrate_ids,
            });
        }
        self.advance_to_active_thread_reload(generation)
    }

    /// Advances single-flight recovery once `CoreEvent::PinnedThreadsHydrated` arrives.
    pub fn on_pinned_threads_hydrated(&mut self) -> Option<UiCommand> {
        let RecoveryStage::AwaitingPinnedHydration { generation, .. } = self.stage else {
            return None;
        };
        self.advance_to_active_thread_reload(generation)
    }

    fn advance_to_active_thread_reload(&mut self, generation: u64) -> Option<UiCommand> {
        if let Some((host_id, thread_id, shared_ws)) = self.pending_remote_thread.clone() {
            self.stage = RecoveryStage::AwaitingActiveThreadReload {
                generation,
                target_local_thread: None,
                target_remote: Some((host_id.clone(), thread_id.clone(), shared_ws.clone())),
            };
            return Some(UiCommand::OpenRemoteThread {
                host_id,
                thread_id,
                shared_workspace_id: shared_ws,
                tail_limit: DEFAULT_TRANSCRIPT_PAGE_SIZE,
                stream_queue_capacity: None,
            });
        }
        if let Some(thread_id) = self.pending_local_thread.clone() {
            self.stage = RecoveryStage::AwaitingActiveThreadReload {
                generation,
                target_local_thread: Some(thread_id.clone()),
                target_remote: None,
            };
            return Some(UiCommand::SelectThread {
                thread_id,
                tail_limit: DEFAULT_TRANSCRIPT_PAGE_SIZE,
            });
        }
        self.stage = RecoveryStage::Idle;
        None
    }

    /// Marks active-thread tail reload complete when `ThreadSelected` or `RemoteThreadOpened` arrives.
    pub fn on_active_thread_reloaded(
        &mut self,
        local_id: Option<&str>,
        remote: Option<(&str, &str)>,
    ) {
        let done = match &self.stage {
            RecoveryStage::AwaitingActiveThreadReload {
                target_local_thread,
                target_remote,
                ..
            } => {
                let local_match = target_local_thread
                    .as_deref()
                    .is_some_and(|expected| local_id == Some(expected));
                let remote_match = target_remote
                    .as_ref()
                    .is_some_and(|(h, t, _)| remote == Some((h.as_str(), t.as_str())));
                local_match || remote_match
            }
            _ => false,
        };
        if done {
            self.stage = RecoveryStage::Idle;
            self.pending_local_thread = None;
            self.pending_remote_thread = None;
        }
    }
}
