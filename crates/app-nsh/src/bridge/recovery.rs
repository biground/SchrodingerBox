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

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::time::{Duration, Instant};

use workbench_core::command::{CoreEvent, EventSeqGuard, UiCommand};
use workbench_core::model::{
    DEFAULT_THREAD_SEARCH_PAGE_SIZE, DEFAULT_TRANSCRIPT_PAGE_SIZE, ThreadSummary,
};
use workbench_core::peer::RemoteThreadViewUpdate;

use crate::store::SolicitedHydratePermit;
use crate::theme::UiPreferences;

use super::ingress::collect_local_hydration_ids;

/// Bounded per-stage timeout for runtime recovery phases before emitting `RecoveryTimeout` (`R2-05`).
pub const RECOVERY_STAGE_TIMEOUT: Duration = Duration::from_secs(6);
/// Bounded cap on per-stage superseded-reply ambiguity counter and matching confirmation re-fetch
/// budget (`R2-05`, `P2-03`): aligning both bounds guarantees any burst of `>= 4` consecutive
/// `Lagged` overflows (whether prior snapshots are all lost or all delayed) deterministically
/// proves freshness and succeeds within bounded steps without a false 6 s timeout.
pub const MAX_STALE_DRAIN_PER_STAGE: usize = 16;
/// Maximum bounded confirmation re-fetches allowed per recovery stage after dropping an ambiguous
/// post-`Lagged` reply (`R2-05`, `P2-03`).
pub const MAX_CONFIRM_REFETCHES_PER_STAGE: usize = MAX_STALE_DRAIN_PER_STAGE;
/// Maximum root IDs queried per `HydratePinnedThreads` call in Core (`K/store/search.rs:572`, `I02`).
pub const MAX_CORE_HYDRATE_ROOT_BATCH: usize = 256;
/// Bounded maximum partial non-empty recovery hydration refetches before conservative exit (`I02`).
pub const MAX_PARTIAL_HYDRATE_REFETCHES: usize = 16;
/// Bounded capacity for multi-root hydrate batches popped early by an ambiguous single-item reply
/// (`M03`, `M04`: absorbs the real `threads.len() >= 2` reply without touching the new FIFO front).
const MAX_AMBIGUOUS_SINGLE_POPPED_BATCHES: usize = 8;
/// Bounded maximum follow-up queries chained from ambiguous single-item solicited replies (`M04`).
const MAX_SOLICITED_HYDRATE_FOLLOWUPS: u8 = 4;
/// Bounded capacity for tracked solicited follow-up depth counters (`M04`).
const MAX_SOLICITED_FOLLOWUP_TRACKED_TICKETS: usize = 64;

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

/// Logical phase of a recovery command carried verbatim across backpressure retries (`R2-05`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum RecoveryPhase {
    InitialSnapshot,
    PinnedHydration,
    ActiveThreadReload,
}

/// Identifies the logical recovery step owned by a [`RecoveryCommand`] (`F4`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RecoveryTarget {
    InitialSnapshot,
    PinnedHydration,
    LocalThread(String),
    RemoteThread { host_id: String, thread_id: String },
}

impl RecoveryTarget {
    pub const fn phase(&self) -> RecoveryPhase {
        match self {
            Self::InitialSnapshot => RecoveryPhase::InitialSnapshot,
            Self::PinnedHydration => RecoveryPhase::PinnedHydration,
            Self::LocalThread(_) | Self::RemoteThread { .. } => RecoveryPhase::ActiveThreadReload,
        }
    }
}

/// Recovery metadata retained on queued/backpressured commands until Core accepts them (`R2-05`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecoveryCommandMeta {
    pub generation: u64,
    pub phase: RecoveryPhase,
    pub target: RecoveryTarget,
    pub target_local_seq: Option<i64>,
}

/// Generation-tagged recovery command validated before queueing, across backpressure retries,
/// and immediately prior to dispatch (`F4`, `R2-05`).
#[derive(Debug, Clone)]
pub struct RecoveryCommand {
    pub generation: u64,
    pub target: RecoveryTarget,
    pub command: UiCommand,
}

impl RecoveryCommand {
    pub fn meta(&self) -> RecoveryCommandMeta {
        let target_local_seq = match &self.command {
            UiCommand::SelectThreadAtSeq { target_seq, .. } => Some(*target_seq),
            _ => None,
        };
        RecoveryCommandMeta {
            generation: self.generation,
            phase: self.target.phase(),
            target: self.target.clone(),
            target_local_seq,
        }
    }
}

fn build_local_select_command(thread_id: String, target_local_seq: Option<i64>) -> UiCommand {
    if let Some(target_seq) = target_local_seq {
        UiCommand::SelectThreadAtSeq {
            thread_id,
            target_seq,
            tail_limit: DEFAULT_TRANSCRIPT_PAGE_SIZE,
        }
    } else {
        UiCommand::SelectThread {
            thread_id,
            tail_limit: DEFAULT_TRANSCRIPT_PAGE_SIZE,
        }
    }
}

/// Tracks whether the active recovery stage's command is still unaccepted in backpressure or has
/// been confirmed accepted by Core (`R2-05`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum StageCommandState {
    /// Emitted in `PumpStepOutcome` and not yet reported backpressured or accepted.
    #[default]
    PendingDispatch,
    /// Attempted dispatch and hit `CommandSendError::Backpressure` (100% unaccepted by Core).
    BackpressuredUnaccepted,
    /// Confirmed accepted by Core (`count` accepted commands in the current stage).
    Accepted { count: usize },
}

/// Classification performed strictly BEFORE `reduce()` or stream binding (`R2-05`).
#[derive(Debug, Clone)]
pub enum RecoveryEventDisposition {
    /// Proceed with normal `reduce()` and subsequent coordinator stage progression.
    Accept,
    /// Stale snapshot / mismatched target from an earlier generation or unsolicited Idle reply:
    /// drop BEFORE `reduce()` and NEVER advance the active recovery generation or rebind streams.
    DropStale,
    /// Ambiguous reply arrived while prior-generation in-flight replies could still exist AND the
    /// current stage's command was already accepted: drop BEFORE `reduce()` without mutating model
    /// and dispatch one bounded confirmation re-fetch so recovery still succeeds when the old
    /// reply was genuinely dropped by a second `Lagged` overflow (`R2-05`).
    DropAmbiguousAndRefetch(RecoveryCommand),
}

/// One Core-accepted `HydratePinnedThreads` command queued in strict Core FIFO execution order
/// (`K02`: binds every empty `PinnedThreadsHydrated { threads: [] }` reply to its exact batch).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InFlightHydrateBatch {
    Recovery {
        generation: u64,
        queried_ids: BTreeSet<String>,
    },
    Solicited {
        ticket: u64,
        queried_ids: BTreeSet<String>,
        /// `false` strictly when accepted during `AwaitingInitialState` before `LoadInitialState`
        /// was accepted by Core (meaning Core executes this hydrate before `InitialStateLoaded`);
        /// `true` in every other state (`K02` cross-stage FIFO conservation).
        after_initial_cmd: bool,
    },
}

/// Owner tag for a multi-root batch (`queried_ids.len() >= 2`) popped on an ambiguous single-item
/// `PinnedThreadsHydrated` (`threads.len() == 1`) reply (`M03`, `M04`).
#[derive(Debug, Clone, PartialEq, Eq)]
enum AmbiguousBatchOwner {
    Recovery { generation: u64 },
    Solicited { ticket: u64 },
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
        target_local_seq: Option<i64>,
        target_remote: Option<(String, String, Option<String>)>,
    },
}

/// Deterministic domain-isolated single-flight recovery coordinator (`WO-200 §6.3`, `P1-4`, `F4`, `R2-05`).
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
    pending_local_seq: Option<i64>,
    pending_remote_thread: Option<(String, String, Option<String>)>,
    /// Dispatch / acceptance state of the active stage's recovery command (`R2-05`).
    stage_command_state: StageCommandState,
    /// Number of superseded `InitialStateLoaded` responses potentially still in flight from
    /// earlier generations (may also have been dropped in a second `Lagged` overflow).
    stale_initial_to_drain: usize,
    /// Number of superseded `PinnedThreadsHydrated` responses potentially still in flight from
    /// earlier generations (may also have been dropped in a second `Lagged` overflow).
    stale_hydrate_to_drain: usize,
    /// Number of bounded confirmation re-fetches emitted in the current recovery stage (`R2-05`).
    confirm_refetch_count: usize,
    /// Blocks unsolicited/late `InitialStateLoaded` arriving in `Idle` after cold-start or a
    /// finished/failed/timed-out recovery cycle (`R2-05`).
    block_unsolicited_idle_initial: bool,
    /// Blocks unsolicited/late `PinnedThreadsHydrated` arriving in `Idle` after cold-start or a
    /// finished/failed/timed-out recovery cycle (`R2-05`).
    block_unsolicited_idle_hydrate: bool,
    /// Blocks an unsolicited late `ThreadSelected` from a failed/timed-out active reload in `Idle`
    /// until the user explicitly selects a target or a new recovery begins (`R2-05`).
    block_unsolicited_idle_local_reload: Option<String>,
    /// Counts extra already-accepted local reload/confirmation replies (`accepted_count - 1`) that
    /// may still arrive after `AwaitingActiveThreadReload` returned to `Idle`, preventing them from
    /// overwriting subsequent pagination or newer selections (`R2-04`, `R2-05`).
    idle_extra_local_reload_to_drain: Option<(String, usize)>,
    /// Blocks an unsolicited late `RemoteThreadOpened` from a failed/timed-out active reload in
    /// `Idle` until the user explicitly selects a target or a new recovery begins (`R2-05`).
    block_unsolicited_idle_remote_reload: Option<(String, String)>,
    /// Superseded local `SelectThread` response counts per `thread_id` still potentially in flight
    /// from earlier generations/targets (capped at [`MAX_STALE_DRAIN_PER_STAGE`], `R2-05`).
    stale_local_to_drain: BTreeMap<String, usize>,
    /// Superseded remote `OpenRemoteThread` response counts per `(host_id, thread_id)` still
    /// potentially in flight from earlier generations/targets (capped at [`MAX_STALE_DRAIN_PER_STAGE`],
    /// NEVER cleared by local `InitialStateLoaded` because remote RPC is asynchronous, `R2-05`).
    stale_remote_to_drain: BTreeMap<(String, String), usize>,
    /// Bounded per-stage timeout deadline (`R2-05`).
    stage_deadline: Option<Instant>,
    /// Configurable per-stage timeout duration (defaults to [`RECOVERY_STAGE_TIMEOUT`]).
    stage_timeout: Duration,
    /// Protected FIFO permit queue for Core-accepted `Idle` `HydratePinnedThreads` interaction
    /// reconciliation reads (`C04`). Cleared on `Lagged` / disconnect; unsolicited replies remain
    /// blocked by `block_unsolicited_idle_hydrate`.
    solicited_idle_hydrate_tickets: VecDeque<u64>,
    /// Target-scoped permit queue for Core-accepted `Idle` `HydratePinnedThreads` reconcile reads
    /// (`E04`: unrelated delegated child thread summaries NEVER consume permits).
    solicited_idle_hydrate_permits: VecDeque<SolicitedHydratePermit>,
    /// Ticket carried by the most recently accepted solicited `Idle` `PinnedThreadsHydrated` (`C04`).
    last_accepted_hydrate_reconcile_ticket: Option<u64>,
    /// Exact `(ticket, covered_thread_ids)` matched by the most recently accepted solicited `Idle`
    /// `PinnedThreadsHydrated` frame (`E04`).
    last_matched_hydrate_permit: Option<(u64, BTreeSet<String>)>,
    /// Expected local thread IDs requested during `RecoveryStage::AwaitingPinnedHydration` so
    /// unrelated delegated child thread summaries arriving mid-recovery never end the stage (`E04`).
    expected_recovery_hydrate_ids: BTreeSet<String>,
    /// Full set of local thread IDs actually requested in the current `AwaitingPinnedHydration`
    /// command (retaining page-0-covered IDs so a reply containing active page-0 targets while
    /// remaining off-page targets are archived is never misclassified as unrelated by E04, `P1-2`).
    requested_recovery_hydrate_ids: BTreeSet<String>,
    /// Recovery hydration batches generated for the active stage and awaiting
    /// `record_command_accepted(RecoveryPhase::PinnedHydration)` (`K02`).
    pending_dispatch_recovery_hydrate_batches: VecDeque<(u64, BTreeSet<String>)>,
    /// Strictly FIFO queue of Core-accepted `HydratePinnedThreads` commands (both recovery chunks
    /// and solicited reconcile reads accepted mid-recovery) awaiting replies (`K02`).
    accepted_in_flight_hydrate_batches: VecDeque<InFlightHydrateBatch>,
    /// Bounded history of multi-root batches (`queried_ids.len() >= 2`) popped by a single-item
    /// reply (`threads.len() == 1`), so if that single item was a bypass delegation summary, the
    /// real `threads.len() >= 2` reply is attributed here without disturbing the new FIFO front
    /// (`M03`, `M04`).
    ambiguous_single_popped_batches: VecDeque<(AmbiguousBatchOwner, BTreeSet<String>)>,
    /// Queried local thread IDs confirmed absent/archived by the current solicited
    /// `PinnedThreadsHydrated` frame (`M04`: empty reply or `threads.len() >= 2` partial reply).
    last_hydrate_confirmed_absent_ids: Vec<String>,
    /// Bounded follow-up query `(ticket, unseen_ids)` emitted when a multi-root solicited
    /// `HydratePinnedThreads` receives an ambiguous single-item reply (`M04`).
    last_hydrate_followup_ids: Option<(u64, Vec<String>)>,
    /// Bounded follow-up chain depth per solicited ticket (capped at `MAX_SOLICITED_HYDRATE_FOLLOWUPS`, `M04`).
    solicited_followup_counts: BTreeMap<u64, u8>,
    /// Cross-chunk list of expected local IDs provably confirmed absent/archived by `threads.is_empty()` (`I02`).
    accumulated_recovery_absent_ids: Vec<String>,
    /// Number of bounded partial non-empty recovery hydration refetches issued in this stage (`I02`).
    recovery_hydrate_partial_refetch_count: usize,
    /// Set by `classify_incoming_event_with_context` when the accepted `PinnedThreadsHydrated`
    /// frame only partially covered `expected_recovery_hydrate_ids` (`G03`, `I02`).
    last_recovery_hydrate_partial: bool,
    /// Set when `AwaitingPinnedHydration` reached `MAX_PARTIAL_HYDRATE_REFETCHES` without proving
    /// remaining expected targets absent (`I02`: preserve unconfirmed caches, tabs, and locks).
    last_recovery_hydrate_unconfirmed_exit: bool,
    /// Remaining expected recovery thread IDs confirmed absent/archived by the completing
    /// `AwaitingPinnedHydration` frame (`G03`, `I02`).
    last_recovery_hydrate_absent_ids: Vec<String>,
    /// Timestamp when the active recovery cycle began (`R2-P2-04`).
    recovery_started_at: Option<Instant>,
    /// Start timestamp of the most recently completed recovery cycle (`R2-P2-04`).
    last_finished_recovery_started_at: Option<Instant>,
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
            pending_local_seq: None,
            pending_remote_thread: None,
            stage_command_state: StageCommandState::PendingDispatch,
            stale_initial_to_drain: 0,
            stale_hydrate_to_drain: 0,
            confirm_refetch_count: 0,
            block_unsolicited_idle_initial: false,
            block_unsolicited_idle_hydrate: false,
            block_unsolicited_idle_local_reload: None,
            idle_extra_local_reload_to_drain: None,
            block_unsolicited_idle_remote_reload: None,
            stale_local_to_drain: BTreeMap::new(),
            stale_remote_to_drain: BTreeMap::new(),
            stage_deadline: None,
            stage_timeout: RECOVERY_STAGE_TIMEOUT,
            solicited_idle_hydrate_tickets: VecDeque::new(),
            solicited_idle_hydrate_permits: VecDeque::new(),
            last_accepted_hydrate_reconcile_ticket: None,
            last_matched_hydrate_permit: None,
            expected_recovery_hydrate_ids: BTreeSet::new(),
            requested_recovery_hydrate_ids: BTreeSet::new(),
            pending_dispatch_recovery_hydrate_batches: VecDeque::new(),
            accepted_in_flight_hydrate_batches: VecDeque::new(),
            ambiguous_single_popped_batches: VecDeque::new(),
            last_hydrate_confirmed_absent_ids: Vec::new(),
            last_hydrate_followup_ids: None,
            solicited_followup_counts: BTreeMap::new(),
            accumulated_recovery_absent_ids: Vec::new(),
            recovery_hydrate_partial_refetch_count: 0,
            last_recovery_hydrate_partial: false,
            last_recovery_hydrate_unconfirmed_exit: false,
            last_recovery_hydrate_absent_ids: Vec::new(),
            recovery_started_at: None,
            last_finished_recovery_started_at: None,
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

    pub fn stage_deadline(&self) -> Option<Instant> {
        self.stage_deadline
    }

    pub fn stage_timeout(&self) -> Duration {
        self.stage_timeout
    }

    pub fn recovery_started_at(&self) -> Option<Instant> {
        self.recovery_started_at
    }

    pub fn last_finished_recovery_started_at(&self) -> Option<Instant> {
        self.last_finished_recovery_started_at
    }

    /// Overrides the per-stage recovery timeout (primarily for deterministic timeout tests).
    pub fn set_stage_timeout(&mut self, timeout: Duration) {
        self.stage_timeout = timeout;
    }

    /// Returns currently isolated targets `(local_thread, remote_host_and_thread)` so failure
    /// exits can keep unaligned threads marked `NeedsPageReload` (`R2-05`).
    pub fn isolated_targets(&self) -> (Option<String>, Option<(String, String)>) {
        (
            self.isolated_local_thread.clone(),
            self.isolated_remote_thread.clone(),
        )
    }

    /// Returns the local thread ID whose authoritative tail transcript has not yet finished
    /// reloading after `InitialStateLoaded` (`R2-04`: `AwaitingPinnedHydration` or
    /// `AwaitingActiveThreadReload` targeting a local thread).
    pub fn pending_local_reload_thread(&self) -> Option<&str> {
        match &self.stage {
            RecoveryStage::AwaitingPinnedHydration { .. } => {
                if self.pending_remote_thread.is_none() {
                    self.pending_local_thread.as_deref()
                } else {
                    None
                }
            }
            RecoveryStage::AwaitingActiveThreadReload {
                target_local_thread,
                target_remote,
                ..
            } => {
                if target_remote.is_none() {
                    target_local_thread.as_deref()
                } else {
                    None
                }
            }
            RecoveryStage::Idle | RecoveryStage::AwaitingInitialState { .. } => None,
        }
    }

    /// Returns the active [`RecoveryCommandMeta`] when currently in
    /// [`RecoveryStage::AwaitingActiveThreadReload`] (`R2-05`), allowing ordinary user navigation
    /// commands mid-recovery to participate in unified acceptance and backpressure tracking.
    pub fn active_reload_meta(&self) -> Option<RecoveryCommandMeta> {
        let RecoveryStage::AwaitingActiveThreadReload {
            generation,
            target_local_thread,
            target_local_seq,
            target_remote,
        } = &self.stage
        else {
            return None;
        };
        if let Some((host_id, thread_id, _)) = target_remote {
            return Some(RecoveryCommandMeta {
                generation: *generation,
                phase: RecoveryPhase::ActiveThreadReload,
                target: RecoveryTarget::RemoteThread {
                    host_id: host_id.clone(),
                    thread_id: thread_id.clone(),
                },
                target_local_seq: None,
            });
        }
        if let Some(thread_id) = target_local_thread {
            return Some(RecoveryCommandMeta {
                generation: *generation,
                phase: RecoveryPhase::ActiveThreadReload,
                target: RecoveryTarget::LocalThread(thread_id.clone()),
                target_local_seq: *target_local_seq,
            });
        }
        None
    }

    /// Validates that `meta` still matches the active recovery `generation`, `phase`, and `target`
    /// (`F4`, `R2-05`: checked before dispatch AND before every backpressure retry).
    pub fn is_meta_valid(&self, meta: &RecoveryCommandMeta) -> bool {
        if meta.generation != self.generation {
            return false;
        }
        match (&self.stage, &meta.phase, &meta.target) {
            (
                RecoveryStage::AwaitingInitialState { generation, .. },
                RecoveryPhase::InitialSnapshot,
                RecoveryTarget::InitialSnapshot,
            ) => *generation == meta.generation,
            (
                RecoveryStage::AwaitingPinnedHydration { generation, .. },
                RecoveryPhase::PinnedHydration,
                RecoveryTarget::PinnedHydration,
            ) => *generation == meta.generation,
            (
                RecoveryStage::AwaitingActiveThreadReload {
                    generation,
                    target_local_thread,
                    target_local_seq,
                    ..
                },
                RecoveryPhase::ActiveThreadReload,
                RecoveryTarget::LocalThread(tid),
            ) => {
                *generation == meta.generation
                    && target_local_thread.as_deref() == Some(tid.as_str())
                    && *target_local_seq == meta.target_local_seq
            }
            (
                RecoveryStage::AwaitingActiveThreadReload {
                    generation,
                    target_remote,
                    ..
                },
                RecoveryPhase::ActiveThreadReload,
                RecoveryTarget::RemoteThread { host_id, thread_id },
            ) => {
                *generation == meta.generation
                    && target_remote
                        .as_ref()
                        .is_some_and(|(h, t, _)| h == host_id && t == thread_id)
            }
            _ => false,
        }
    }

    /// Validates that `cmd` still matches the active recovery `generation` and `stage` (`F4`).
    pub fn is_command_valid(&self, cmd: &RecoveryCommand) -> bool {
        self.is_meta_valid(&cmd.meta())
    }

    /// Records that `CoreRuntime` accepted a recovery command matching the current stage (`R2-05`).
    /// Enables exact single-flight stale-response tracking if a newer `Lagged` supersedes it, and
    /// promotes the matching pending recovery hydration batch into Core FIFO order (`K02`).
    pub fn record_command_accepted(&mut self, meta: &RecoveryCommandMeta) {
        if self.is_meta_valid(meta) {
            let next_count = match self.stage_command_state {
                StageCommandState::Accepted { count } => count.saturating_add(1),
                StageCommandState::PendingDispatch | StageCommandState::BackpressuredUnaccepted => {
                    1
                }
            };
            self.stage_command_state = StageCommandState::Accepted { count: next_count };
            if meta.phase == RecoveryPhase::PinnedHydration
                && let Some(pos) = self
                    .pending_dispatch_recovery_hydrate_batches
                    .iter()
                    .position(|(batch_gen, _)| *batch_gen == meta.generation)
                && let Some((generation, queried_ids)) =
                    self.pending_dispatch_recovery_hydrate_batches.remove(pos)
            {
                self.accepted_in_flight_hydrate_batches
                    .push_back(InFlightHydrateBatch::Recovery {
                        generation,
                        queried_ids,
                    });
            }
        }
    }

    /// Records that a recovery command matching the current stage hit `Backpressure` and is still
    /// queued unaccepted (`R2-05`): while unaccepted, any arriving same-type snapshot is 100% stale.
    pub fn record_command_backpressured(&mut self, meta: &RecoveryCommandMeta) {
        if self.is_meta_valid(meta)
            && matches!(self.stage_command_state, StageCommandState::PendingDispatch)
        {
            self.stage_command_state = StageCommandState::BackpressuredUnaccepted;
        }
    }

    /// Re-arms acceptance of one `InitialStateLoaded` reply in `Idle` (e.g. startup watchdog retry).
    pub fn allow_idle_initial_snapshot(&mut self) {
        self.block_unsolicited_idle_initial = false;
    }

    /// Re-arms acceptance of one `PinnedThreadsHydrated` reply in `Idle` after explicit hydration.
    pub fn allow_idle_pinned_hydration(&mut self) {
        self.block_unsolicited_idle_hydrate = false;
    }

    /// Registers one protected `Idle` `PinnedThreadsHydrated` permit for `ticket` strictly after
    /// Core accepts the solicited `HydratePinnedThreads` command (`C04`).
    pub fn arm_accepted_idle_hydrate_ticket(&mut self, ticket: u64) {
        self.solicited_idle_hydrate_tickets.push_back(ticket);
    }

    /// Registers a target-scoped `Idle` `PinnedThreadsHydrated` permit strictly after Core accepts
    /// the solicited `HydratePinnedThreads` command (`E04`, `K02`).
    pub fn arm_accepted_idle_hydrate_permit(&mut self, permit: SolicitedHydratePermit) {
        let after_initial_cmd = !matches!(self.stage, RecoveryStage::AwaitingInitialState { .. })
            || matches!(self.stage_command_state, StageCommandState::Accepted { .. });
        self.accepted_in_flight_hydrate_batches
            .push_back(InFlightHydrateBatch::Solicited {
                ticket: permit.ticket,
                queried_ids: permit.remaining_thread_ids.clone(),
                after_initial_cmd,
            });
        self.solicited_idle_hydrate_permits.push_back(permit);
    }

    fn remove_solicited_ticket_from_idle_queues(&mut self, ticket: u64) {
        if let Some(pos) = self
            .solicited_idle_hydrate_permits
            .iter()
            .position(|p| p.ticket == ticket)
        {
            self.solicited_idle_hydrate_permits.remove(pos);
        }
        if let Some(tpos) = self
            .solicited_idle_hydrate_tickets
            .iter()
            .position(|&t| t == ticket)
        {
            self.solicited_idle_hydrate_tickets.remove(tpos);
        }
    }

    fn batch_can_produce_threads(
        queried_ids: &BTreeSet<String>,
        threads: &[ThreadSummary],
    ) -> bool {
        if queried_ids.is_empty() || threads.is_empty() {
            return false;
        }
        let any_hit = threads.iter().any(|t| queried_ids.contains(&t.id));
        let all_roots_in_query = threads
            .iter()
            .filter(|t| t.parent_thread_id.is_none())
            .all(|t| queried_ids.contains(&t.id));
        any_hit && all_roots_in_query
    }

    fn record_ambiguous_single_popped_batch(
        &mut self,
        owner: AmbiguousBatchOwner,
        queried_ids: BTreeSet<String>,
    ) {
        if queried_ids.len() < 2 {
            return;
        }
        while self.ambiguous_single_popped_batches.len() >= MAX_AMBIGUOUS_SINGLE_POPPED_BATCHES {
            let _ = self.ambiguous_single_popped_batches.pop_front();
        }
        self.ambiguous_single_popped_batches
            .push_back((owner, queried_ids));
    }

    fn settle_solicited_batch_empty(&mut self, ticket: u64, queried_ids: BTreeSet<String>) {
        self.remove_solicited_ticket_from_idle_queues(ticket);
        self.solicited_followup_counts.remove(&ticket);
        self.ambiguous_single_popped_batches.retain(|(owner, _)| {
            !matches!(owner, AmbiguousBatchOwner::Solicited { ticket: t } if *t == ticket)
        });
        self.last_accepted_hydrate_reconcile_ticket = Some(ticket);
        self.last_matched_hydrate_permit = Some((ticket, BTreeSet::new()));
        self.last_hydrate_confirmed_absent_ids = queried_ids.into_iter().collect();
    }

    fn settle_solicited_batch_multi(
        &mut self,
        ticket: u64,
        queried_ids: BTreeSet<String>,
        threads: &[ThreadSummary],
    ) {
        self.remove_solicited_ticket_from_idle_queues(ticket);
        self.solicited_followup_counts.remove(&ticket);
        self.ambiguous_single_popped_batches.retain(|(owner, _)| {
            !matches!(owner, AmbiguousBatchOwner::Solicited { ticket: t } if *t == ticket)
        });
        let hydrated_ids: BTreeSet<&str> = threads.iter().map(|t| t.id.as_str()).collect();
        let covered: BTreeSet<String> = queried_ids
            .iter()
            .filter(|id| hydrated_ids.contains(id.as_str()))
            .cloned()
            .collect();
        let confirmed_absent: Vec<String> = queried_ids
            .into_iter()
            .filter(|id| !hydrated_ids.contains(id.as_str()))
            .collect();
        self.last_accepted_hydrate_reconcile_ticket = Some(ticket);
        self.last_matched_hydrate_permit = Some((ticket, covered));
        self.last_hydrate_confirmed_absent_ids = confirmed_absent;
    }

    fn settle_solicited_batch_single(
        &mut self,
        ticket: u64,
        queried_ids: BTreeSet<String>,
        hit_id: &str,
    ) {
        self.remove_solicited_ticket_from_idle_queues(ticket);
        let unseen: Vec<String> = queried_ids
            .iter()
            .filter(|id| id.as_str() != hit_id)
            .cloned()
            .collect();
        if !unseen.is_empty() {
            self.record_ambiguous_single_popped_batch(
                AmbiguousBatchOwner::Solicited { ticket },
                queried_ids,
            );
            let count = self
                .solicited_followup_counts
                .get(&ticket)
                .copied()
                .unwrap_or(0);
            if count < MAX_SOLICITED_HYDRATE_FOLLOWUPS {
                while self.solicited_followup_counts.len() >= MAX_SOLICITED_FOLLOWUP_TRACKED_TICKETS
                    && !self.solicited_followup_counts.contains_key(&ticket)
                {
                    let _ = self.solicited_followup_counts.pop_first();
                }
                self.solicited_followup_counts
                    .insert(ticket, count.saturating_add(1));
                self.last_hydrate_followup_ids = Some((ticket, unseen));
            }
        } else {
            self.solicited_followup_counts.remove(&ticket);
        }
        let mut covered = BTreeSet::new();
        covered.insert(hit_id.to_owned());
        self.last_accepted_hydrate_reconcile_ticket = Some(ticket);
        self.last_matched_hydrate_permit = Some((ticket, covered));
    }

    fn apply_recovery_hydrated_threads(&mut self, generation: u64, threads: &[ThreadSummary]) {
        if !self.expected_recovery_hydrate_ids.is_empty() {
            for t in threads {
                self.expected_recovery_hydrate_ids.remove(&t.id);
                self.requested_recovery_hydrate_ids.remove(&t.id);
            }
            if self.expected_recovery_hydrate_ids.is_empty() {
                self.last_recovery_hydrate_absent_ids =
                    std::mem::take(&mut self.accumulated_recovery_absent_ids);
                self.last_recovery_hydrate_partial = false;
            } else if self.has_in_flight_recovery_hydrate_covering_expected(generation) {
                // K02: an in-flight recovery chunk still covers remaining expected roots —
                // stay in `AwaitingPinnedHydration` without emitting a duplicate chunk or
                // burning partial refetch budget!
                self.last_recovery_hydrate_partial = true;
            } else if self.recovery_hydrate_partial_refetch_count < MAX_PARTIAL_HYDRATE_REFETCHES {
                self.recovery_hydrate_partial_refetch_count = self
                    .recovery_hydrate_partial_refetch_count
                    .saturating_add(1);
                self.last_recovery_hydrate_partial = true;
            } else {
                // I02 + L12: bounded refetch cap reached without proving remaining targets
                // absent — exit conservatively while keeping unconfirmed caches, tabs,
                // and uncertain locks intact (flush ONLY previously empty-confirmed IDs).
                self.last_recovery_hydrate_absent_ids =
                    std::mem::take(&mut self.accumulated_recovery_absent_ids);
                self.expected_recovery_hydrate_ids.clear();
                self.requested_recovery_hydrate_ids.clear();
                self.pending_dispatch_recovery_hydrate_batches.clear();
                self.accepted_in_flight_hydrate_batches
                    .retain(|b| matches!(b, InFlightHydrateBatch::Solicited { .. }));
                self.ambiguous_single_popped_batches
                    .retain(|(owner, _)| matches!(owner, AmbiguousBatchOwner::Solicited { .. }));
                self.last_recovery_hydrate_partial = false;
                self.last_recovery_hydrate_unconfirmed_exit = true;
            }
        } else if !self.accumulated_recovery_absent_ids.is_empty() {
            self.last_recovery_hydrate_absent_ids =
                std::mem::take(&mut self.accumulated_recovery_absent_ids);
        }
    }

    /// Consumes the ticket of the most recently accepted solicited `Idle` `PinnedThreadsHydrated` (`C04`).
    pub fn take_last_accepted_hydrate_reconcile_ticket(&mut self) -> Option<u64> {
        self.last_accepted_hydrate_reconcile_ticket.take()
    }

    /// Consumes the matched `(ticket, covered_thread_ids)` of the most recently accepted solicited
    /// `PinnedThreadsHydrated` frame (`E04`, `M02`, `M03`, `M04`).
    pub fn take_last_matched_hydrate_permit(&mut self) -> Option<(u64, BTreeSet<String>)> {
        self.last_matched_hydrate_permit.take()
    }

    /// Consumes the queried local thread IDs confirmed absent/archived by the current solicited
    /// `PinnedThreadsHydrated` frame (`M04`).
    pub fn take_last_hydrate_confirmed_absent_ids(&mut self) -> Vec<String> {
        std::mem::take(&mut self.last_hydrate_confirmed_absent_ids)
    }

    /// Consumes any bounded follow-up `(ticket, unseen_ids)` emitted for an ambiguous single-item
    /// solicited reply (`M04`).
    pub fn take_last_hydrate_followup_ids(&mut self) -> Option<(u64, Vec<String>)> {
        self.last_hydrate_followup_ids.take()
    }

    /// Classifies an incoming `Error("HydratePinnedThreads")` strictly against the FIFO front of
    /// Core-accepted in-flight hydrate batches (`N11`):
    /// - Returns `Some(ticket)` if the FIFO front was `Solicited(ticket)` (pops it from both
    ///   `accepted_in_flight_hydrate_batches` and `solicited_idle_hydrate_*` queues).
    /// - Returns `None` if the FIFO front was `Recovery` (pops that `Recovery` batch only, leaving
    ///   all queued `Solicited` batches untouched!) or if no accepted batch existed.
    pub fn classify_and_pop_front_hydrate_error(&mut self) -> Option<u64> {
        if let Some(front) = self.accepted_in_flight_hydrate_batches.pop_front() {
            match front {
                InFlightHydrateBatch::Solicited { ticket, .. } => {
                    self.remove_solicited_ticket_from_idle_queues(ticket);
                    self.solicited_followup_counts.remove(&ticket);
                    self.ambiguous_single_popped_batches.retain(|(owner, _)| {
                        !matches!(owner, AmbiguousBatchOwner::Solicited { ticket: t } if *t == ticket)
                    });
                    return Some(ticket);
                }
                InFlightHydrateBatch::Recovery { .. } => {
                    return None;
                }
            }
        }
        if !self.is_recovering() {
            if let Some(permit) = self.solicited_idle_hydrate_permits.pop_front() {
                if let Some(tpos) = self
                    .solicited_idle_hydrate_tickets
                    .iter()
                    .position(|&t| t == permit.ticket)
                {
                    self.solicited_idle_hydrate_tickets.remove(tpos);
                }
                self.solicited_followup_counts.remove(&permit.ticket);
                return Some(permit.ticket);
            }
            if let Some(ticket) = self.solicited_idle_hydrate_tickets.pop_front() {
                self.solicited_followup_counts.remove(&ticket);
                return Some(ticket);
            }
        }
        None
    }

    /// Reclaims the oldest orphan solicited `Idle` hydration permit on `Error("HydratePinnedThreads")` (`E04`, `K02`, `N11`).
    pub fn reclaim_front_solicited_idle_hydrate_permit(&mut self) {
        let _ = self.classify_and_pop_front_hydrate_error();
    }

    /// If currently recovering and the front Core-accepted in-flight `HydratePinnedThreads` batch
    /// is a non-recovery `Solicited` read, reclaims it and returns `true` so a solicited error
    /// never aborts active recovery (`K02`, `N11`).
    pub fn reclaim_front_in_flight_solicited_hydrate_if_front(&mut self) -> bool {
        if !matches!(
            self.accepted_in_flight_hydrate_batches.front(),
            Some(InFlightHydrateBatch::Solicited { .. })
        ) {
            return false;
        }
        self.classify_and_pop_front_hydrate_error().is_some()
    }

    #[cfg(test)]
    pub(crate) fn push_accepted_recovery_hydrate_batch_for_test(
        &mut self,
        generation: u64,
        queried_ids: BTreeSet<String>,
    ) {
        self.accepted_in_flight_hydrate_batches
            .push_back(InFlightHydrateBatch::Recovery {
                generation,
                queried_ids,
            });
    }

    #[cfg(test)]
    pub(crate) fn pending_solicited_hydrate_counts_for_test(&self) -> (usize, usize) {
        let in_flight = self
            .accepted_in_flight_hydrate_batches
            .iter()
            .filter(|b| matches!(b, InFlightHydrateBatch::Solicited { .. }))
            .count();
        (in_flight, self.solicited_idle_hydrate_permits.len())
    }

    /// Builds the initial `<= MAX_CORE_HYDRATE_ROOT_BATCH` hydration batch prioritizing off-page
    /// `expected_recovery_hydrate_ids`, queues it in `pending_dispatch_recovery_hydrate_batches`,
    /// updates `requested_recovery_hydrate_ids`, and returns the bounded batch to dispatch (`I02`, `K02`).
    pub fn prepare_initial_recovery_hydrate_batch(
        &mut self,
        all_hydrate_ids: &[String],
        page0_ids: &BTreeSet<String>,
    ) -> Vec<String> {
        for id in all_hydrate_ids {
            self.expected_recovery_hydrate_ids.insert(id.clone());
        }
        for id in page0_ids {
            self.expected_recovery_hydrate_ids.remove(id);
        }
        let mut batch = Vec::with_capacity(all_hydrate_ids.len().min(MAX_CORE_HYDRATE_ROOT_BATCH));
        for id in &self.expected_recovery_hydrate_ids {
            if batch.len() >= MAX_CORE_HYDRATE_ROOT_BATCH {
                break;
            }
            batch.push(id.clone());
        }
        if batch.len() < MAX_CORE_HYDRATE_ROOT_BATCH {
            for id in all_hydrate_ids {
                if batch.len() >= MAX_CORE_HYDRATE_ROOT_BATCH {
                    break;
                }
                if !self.expected_recovery_hydrate_ids.contains(id)
                    && !batch.iter().any(|existing| existing == id)
                {
                    batch.push(id.clone());
                }
            }
        }
        let batch_set: BTreeSet<String> = batch.iter().cloned().collect();
        self.pending_dispatch_recovery_hydrate_batches.clear();
        if !batch_set.is_empty() {
            self.pending_dispatch_recovery_hydrate_batches
                .push_back((self.generation, batch_set.clone()));
        }
        self.requested_recovery_hydrate_ids = batch_set
            .union(&self.expected_recovery_hydrate_ids)
            .cloned()
            .collect();
        batch
    }

    /// Returns `true` when at least one in-flight (accepted or pending-dispatch) `Recovery`
    /// hydration batch for `generation` still covers at least one remaining ID in
    /// `expected_recovery_hydrate_ids` (`K02`).
    fn has_in_flight_recovery_hydrate_covering_expected(&self, generation: u64) -> bool {
        if self.expected_recovery_hydrate_ids.is_empty() {
            return false;
        }
        let in_accepted = self.accepted_in_flight_hydrate_batches.iter().any(|b| {
            matches!(
                b,
                InFlightHydrateBatch::Recovery {
                    generation: g,
                    queried_ids,
                } if *g == generation
                    && queried_ids
                        .iter()
                        .any(|id| self.expected_recovery_hydrate_ids.contains(id))
            )
        });
        if in_accepted {
            return true;
        }
        self.pending_dispatch_recovery_hydrate_batches
            .iter()
            .any(|(g, queried_ids)| {
                *g == generation
                    && queried_ids
                        .iter()
                        .any(|id| self.expected_recovery_hydrate_ids.contains(id))
            })
    }

    /// Returns `true` when the most recently accepted `AwaitingPinnedHydration` frame only
    /// partially covered `expected_recovery_hydrate_ids` (`G03`, `I02`).
    pub fn is_last_recovery_hydrate_partial(&self) -> bool {
        self.last_recovery_hydrate_partial
    }

    /// Returns `true` when `AwaitingPinnedHydration` exited conservatively after reaching
    /// `MAX_PARTIAL_HYDRATE_REFETCHES` without proving remaining targets absent (`I02`).
    pub fn is_last_recovery_hydrate_unconfirmed_exit(&self) -> bool {
        self.last_recovery_hydrate_unconfirmed_exit
    }

    /// Consumes the remaining expected recovery thread IDs confirmed absent/archived by the
    /// completing `AwaitingPinnedHydration` frame (`G03`).
    pub fn take_last_recovery_hydrate_absent_ids(&mut self) -> Vec<String> {
        std::mem::take(&mut self.last_recovery_hydrate_absent_ids)
    }

    /// Clears all pending solicited `Idle` hydration permits (e.g. on `Lagged` or disconnect, `C04`, `E04`).
    pub fn clear_solicited_idle_hydrate_tickets(&mut self) {
        self.solicited_idle_hydrate_tickets.clear();
        self.solicited_idle_hydrate_permits.clear();
        self.accepted_in_flight_hydrate_batches
            .retain(|b| !matches!(b, InFlightHydrateBatch::Solicited { .. }));
        self.ambiguous_single_popped_batches
            .retain(|(owner, _)| !matches!(owner, AmbiguousBatchOwner::Solicited { .. }));
        self.solicited_followup_counts.clear();
        self.last_accepted_hydrate_reconcile_ticket = None;
        self.last_matched_hydrate_permit = None;
        self.last_hydrate_confirmed_absent_ids.clear();
        self.last_hydrate_followup_ids = None;
    }

    fn note_superseded_in_flight(&mut self, supersede_hydrates: bool) {
        let accepted_count = match self.stage_command_state {
            StageCommandState::Accepted { count } => count,
            StageCommandState::PendingDispatch | StageCommandState::BackpressuredUnaccepted => 0,
        };
        let in_flight_hydrates = self.accepted_in_flight_hydrate_batches.len();
        self.stage_command_state = StageCommandState::PendingDispatch;
        self.confirm_refetch_count = 0;
        if supersede_hydrates {
            let hydrate_superseded = match &self.stage {
                RecoveryStage::AwaitingPinnedHydration { .. } => {
                    accepted_count.max(in_flight_hydrates)
                }
                _ => in_flight_hydrates,
            };
            if hydrate_superseded > 0 {
                self.stale_hydrate_to_drain = self
                    .stale_hydrate_to_drain
                    .saturating_add(hydrate_superseded)
                    .min(MAX_STALE_DRAIN_PER_STAGE);
            }
        }
        if accepted_count == 0 {
            return;
        }
        match &self.stage {
            RecoveryStage::Idle | RecoveryStage::AwaitingPinnedHydration { .. } => {}
            RecoveryStage::AwaitingInitialState { .. } => {
                self.stale_initial_to_drain = self
                    .stale_initial_to_drain
                    .saturating_add(accepted_count)
                    .min(MAX_STALE_DRAIN_PER_STAGE);
            }
            RecoveryStage::AwaitingActiveThreadReload {
                target_local_thread,
                target_remote,
                ..
            } => {
                if let Some(tid) = target_local_thread {
                    let entry = self.stale_local_to_drain.entry(tid.clone()).or_insert(0);
                    *entry = entry
                        .saturating_add(accepted_count)
                        .min(MAX_STALE_DRAIN_PER_STAGE);
                }
                if let Some((h, t, _)) = target_remote {
                    let entry = self
                        .stale_remote_to_drain
                        .entry((h.clone(), t.clone()))
                        .or_insert(0);
                    *entry = entry
                        .saturating_add(accepted_count)
                        .min(MAX_STALE_DRAIN_PER_STAGE);
                }
            }
        }
    }

    /// Immediately updates the recovery reload target when the user switches sessions, changes
    /// `target_local_seq` on the same local thread, or enters blank `NewThread` mid-recovery
    /// (`F4`, `R2-04`, `R2-05`, `R2-06`).
    pub fn update_user_target(
        &mut self,
        local_thread: Option<String>,
        target_local_seq: Option<i64>,
        remote_thread: Option<(String, String, Option<String>)>,
    ) {
        // Explicit target change supersedes any prior abandoned Idle active-reload block or
        // leftover confirmation drain counter.
        self.block_unsolicited_idle_local_reload = None;
        self.block_unsolicited_idle_remote_reload = None;
        self.idle_extra_local_reload_to_drain = None;
        if !self.is_recovering() {
            return;
        }
        let effective_local_seq = if local_thread.is_some() && remote_thread.is_none() {
            target_local_seq
        } else {
            None
        };
        let target_changed = self.pending_local_thread != local_thread
            || self.pending_local_seq != effective_local_seq
            || self.pending_remote_thread != remote_thread;
        if target_changed && matches!(self.stage, RecoveryStage::AwaitingActiveThreadReload { .. })
        {
            self.note_superseded_in_flight(false);
        }
        self.pending_local_thread = local_thread.clone();
        self.pending_local_seq = effective_local_seq;
        self.pending_remote_thread = remote_thread.clone();
        self.isolated_local_thread = local_thread.clone();
        self.isolated_remote_thread = remote_thread
            .as_ref()
            .map(|(h, t, _)| (h.clone(), t.clone()));
        if let RecoveryStage::AwaitingActiveThreadReload {
            target_local_thread,
            target_local_seq: stage_local_seq,
            target_remote,
            ..
        } = &mut self.stage
        {
            // R2-05 / R2-06: navigating to blank `NewThread` `(None, None)` cancels stale thread reload.
            if local_thread.is_none() && remote_thread.is_none() {
                self.finish_recovery();
                return;
            }
            *target_local_thread = local_thread;
            *stage_local_seq = effective_local_seq;
            *target_remote = remote_thread;
            self.stage_deadline = Some(Instant::now() + self.stage_timeout);
        }
    }

    /// Completes `AwaitingActiveThreadReload` immediately when an intra-batch target convergence
    /// switched to an already-resident target that needs no reload command (`R2-06`).
    pub fn complete_active_reload_already_resident(&mut self) -> bool {
        if matches!(self.stage, RecoveryStage::AwaitingActiveThreadReload { .. }) {
            self.finish_recovery();
            true
        } else {
            false
        }
    }

    /// Builds the generation-tagged reload command for the current `AwaitingActiveThreadReload`
    /// target, preserving `target_local_seq` via `SelectThreadAtSeq` (`R2-04`, `R2-05`, `R2-06`).
    pub fn build_active_reload_command(&self) -> Option<RecoveryCommand> {
        let RecoveryStage::AwaitingActiveThreadReload {
            generation,
            target_local_thread,
            target_local_seq,
            target_remote,
        } = &self.stage
        else {
            return None;
        };
        if let Some((host_id, thread_id, shared_ws)) = target_remote.clone() {
            return Some(RecoveryCommand {
                generation: *generation,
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
        if let Some(thread_id) = target_local_thread.clone() {
            return Some(RecoveryCommand {
                generation: *generation,
                target: RecoveryTarget::LocalThread(thread_id.clone()),
                command: build_local_select_command(thread_id, *target_local_seq),
            });
        }
        None
    }

    /// Convenience wrapper over [`Self::classify_incoming_event_with_context`] for callers without
    /// active preferences or backpressure queue inspection.
    pub fn classify_incoming_event(&mut self, event: &CoreEvent) -> RecoveryEventDisposition {
        self.classify_incoming_event_with_context(event, &UiPreferences::default(), false)
    }

    /// Validates an incoming snapshot / open event **strictly BEFORE `reduce()` or stream binding**
    /// (`R2-05`).
    ///
    /// Guarantees all four R2-05 invariants deterministically:
    /// 1. In `Idle`, late/unsolicited `InitialStateLoaded` and `PinnedThreadsHydrated` arriving
    ///    after cold-start or recovery failure/timeout are dropped BEFORE `reduce()`.
    /// 2. While the current stage's command is still unaccepted in backpressure, any same-type
    ///    reply is 100% stale and dropped BEFORE `reduce()` without emitting extra commands.
    /// 3. When a prior-generation command was accepted and could either still be in flight OR have
    ///    been dropped during a second `Lagged` overflow (`stale_*_to_drain > 0`), an arriving
    ///    ambiguous reply is dropped BEFORE `reduce()` AND triggers one bounded confirmation
    ///    re-fetch so recovery succeeds in BOTH the "old + new" AND "old dropped, only new" cases.
    /// 4. Snapshots arriving in a mismatched recovery stage are always dropped BEFORE `reduce()`.
    pub fn classify_incoming_event_with_context(
        &mut self,
        event: &CoreEvent,
        prefs: &UiPreferences,
        current_stage_queued_in_backpressure: bool,
    ) -> RecoveryEventDisposition {
        if !self.is_recovering() {
            return match event {
                CoreEvent::InitialStateLoaded(_) => {
                    if self.block_unsolicited_idle_initial {
                        RecoveryEventDisposition::DropStale
                    } else {
                        self.block_unsolicited_idle_initial = true;
                        RecoveryEventDisposition::Accept
                    }
                }
                CoreEvent::PinnedThreadsHydrated { threads } => {
                    self.last_matched_hydrate_permit = None;
                    self.last_accepted_hydrate_reconcile_ticket = None;
                    self.last_hydrate_confirmed_absent_ids.clear();
                    self.last_hydrate_followup_ids = None;
                    self.last_recovery_hydrate_partial = false;
                    self.last_recovery_hydrate_unconfirmed_exit = false;
                    self.last_recovery_hydrate_absent_ids.clear();

                    // M03 + M04: strict Core FIFO single-batch consumption in `Idle`.
                    // Rule A (`len == 0`): strictly pop front 1 physical command.
                    if threads.is_empty() {
                        if let Some(InFlightHydrateBatch::Solicited {
                            ticket,
                            queried_ids,
                            ..
                        }) = self.accepted_in_flight_hydrate_batches.pop_front()
                        {
                            self.settle_solicited_batch_empty(ticket, queried_ids);
                            return RecoveryEventDisposition::Accept;
                        }
                        if let Some(permit) = self.solicited_idle_hydrate_permits.pop_front() {
                            self.settle_solicited_batch_empty(
                                permit.ticket,
                                permit.remaining_thread_ids,
                            );
                            return RecoveryEventDisposition::Accept;
                        }
                        if let Some(ticket) = self.solicited_idle_hydrate_tickets.pop_front() {
                            self.solicited_followup_counts.remove(&ticket);
                            self.last_accepted_hydrate_reconcile_ticket = Some(ticket);
                            self.last_matched_hydrate_permit = Some((ticket, BTreeSet::new()));
                            return RecoveryEventDisposition::Accept;
                        }
                        if self.block_unsolicited_idle_hydrate {
                            return RecoveryEventDisposition::DropStale;
                        }
                        self.block_unsolicited_idle_hydrate = true;
                        return RecoveryEventDisposition::Accept;
                    }

                    // Rule B (`len >= 2`): 100% excludes single-item delegation summaries; strictly
                    // settles ONE physical batch (ambiguous previously-popped multi-root batch if
                    // front cannot produce `threads`, otherwise FIFO front only — never leaving
                    // un-dispatched remnants!).
                    if threads.len() >= 2 {
                        let front_can_produce = self
                            .accepted_in_flight_hydrate_batches
                            .front()
                            .is_some_and(|b| match b {
                                InFlightHydrateBatch::Solicited { queried_ids, .. } => {
                                    Self::batch_can_produce_threads(queried_ids, threads)
                                }
                                InFlightHydrateBatch::Recovery { .. } => false,
                            });
                        if !front_can_produce
                            && let Some(pos) = self.ambiguous_single_popped_batches.iter().position(
                                |(owner, q)| {
                                    matches!(owner, AmbiguousBatchOwner::Solicited { .. })
                                        && Self::batch_can_produce_threads(q, threads)
                                },
                            )
                            && let Some((AmbiguousBatchOwner::Solicited { ticket }, prev_q)) =
                                self.ambiguous_single_popped_batches.remove(pos)
                        {
                            self.settle_solicited_batch_multi(ticket, prev_q, threads);
                            return RecoveryEventDisposition::Accept;
                        }
                        if let Some(InFlightHydrateBatch::Solicited {
                            ticket,
                            queried_ids,
                            ..
                        }) = self.accepted_in_flight_hydrate_batches.pop_front()
                        {
                            self.settle_solicited_batch_multi(ticket, queried_ids, threads);
                            return RecoveryEventDisposition::Accept;
                        }
                        if let Some(permit) = self.solicited_idle_hydrate_permits.pop_front() {
                            self.settle_solicited_batch_multi(
                                permit.ticket,
                                permit.remaining_thread_ids,
                                threads,
                            );
                            return RecoveryEventDisposition::Accept;
                        }
                        if let Some(ticket) = self.solicited_idle_hydrate_tickets.pop_front() {
                            self.solicited_followup_counts.remove(&ticket);
                            self.last_accepted_hydrate_reconcile_ticket = Some(ticket);
                            let covered: BTreeSet<String> =
                                threads.iter().map(|t| t.id.clone()).collect();
                            self.last_matched_hydrate_permit = Some((ticket, covered));
                            return RecoveryEventDisposition::Accept;
                        }
                        if self.block_unsolicited_idle_hydrate {
                            return RecoveryEventDisposition::DropStale;
                        }
                        self.block_unsolicited_idle_hydrate = true;
                        return RecoveryEventDisposition::Accept;
                    }

                    // Rule C (`len == 1`, single `[X]`):
                    let single_id = threads[0].id.as_str();
                    let front_matches = matches!(
                        self.accepted_in_flight_hydrate_batches.front(),
                        Some(InFlightHydrateBatch::Solicited { queried_ids, .. })
                            if queried_ids.contains(single_id)
                    );
                    if front_matches
                        && let Some(InFlightHydrateBatch::Solicited {
                            ticket,
                            queried_ids,
                            ..
                        }) = self.accepted_in_flight_hydrate_batches.pop_front()
                    {
                        // Rule C2: pop front completely; emit bounded follow-up for any unseen IDs.
                        self.settle_solicited_batch_single(ticket, queried_ids, single_id);
                        return RecoveryEventDisposition::Accept;
                    }
                    if self.accepted_in_flight_hydrate_batches.is_empty() {
                        if let Some(ticket) = self.solicited_idle_hydrate_tickets.pop_front() {
                            self.solicited_followup_counts.remove(&ticket);
                            self.last_accepted_hydrate_reconcile_ticket = Some(ticket);
                            let mut covered = BTreeSet::new();
                            covered.insert(single_id.to_owned());
                            self.last_matched_hydrate_permit = Some((ticket, covered));
                            return RecoveryEventDisposition::Accept;
                        }
                        if self.block_unsolicited_idle_hydrate {
                            return RecoveryEventDisposition::DropStale;
                        }
                        self.block_unsolicited_idle_hydrate = true;
                        return RecoveryEventDisposition::Accept;
                    }
                    // Rule C1: `[X]` is NOT in front's `queried_ids` -> 100% bypass delegation
                    // summary! Pop 0 batches; if a later solicited batch mentions `X`, accept for
                    // model summary refresh only (`last_matched_hydrate_permit == None`).
                    let later_solicited_mentions_x = self
                        .accepted_in_flight_hydrate_batches
                        .iter()
                        .skip(1)
                        .any(|b| {
                            matches!(
                                b,
                                InFlightHydrateBatch::Solicited { queried_ids, .. }
                                    if queried_ids.contains(single_id)
                            )
                        });
                    if later_solicited_mentions_x {
                        RecoveryEventDisposition::Accept
                    } else if self.block_unsolicited_idle_hydrate {
                        RecoveryEventDisposition::DropStale
                    } else {
                        self.block_unsolicited_idle_hydrate = true;
                        RecoveryEventDisposition::Accept
                    }
                }
                CoreEvent::ThreadSelected { thread, .. } => {
                    if self.block_unsolicited_idle_local_reload.as_deref()
                        == Some(thread.id.as_str())
                    {
                        self.block_unsolicited_idle_local_reload = None;
                        RecoveryEventDisposition::DropStale
                    } else if let Some((ref tid, remaining)) = self.idle_extra_local_reload_to_drain
                        && tid == &thread.id
                    {
                        if remaining <= 1 {
                            self.idle_extra_local_reload_to_drain = None;
                        } else {
                            self.idle_extra_local_reload_to_drain =
                                Some((tid.clone(), remaining - 1));
                        }
                        RecoveryEventDisposition::DropStale
                    } else {
                        RecoveryEventDisposition::Accept
                    }
                }
                CoreEvent::RemoteThreadOpened {
                    host_id, thread, ..
                } => {
                    if self
                        .block_unsolicited_idle_remote_reload
                        .as_ref()
                        .is_some_and(|(h, t)| h == host_id && t == &thread.thread_id)
                    {
                        self.block_unsolicited_idle_remote_reload = None;
                        RecoveryEventDisposition::DropStale
                    } else {
                        RecoveryEventDisposition::Accept
                    }
                }
                _ => RecoveryEventDisposition::Accept,
            };
        }

        let unaccepted_in_backpressure =
            matches!(
                self.stage_command_state,
                StageCommandState::BackpressuredUnaccepted
            ) || (matches!(self.stage_command_state, StageCommandState::PendingDispatch)
                && current_stage_queued_in_backpressure);

        match event {
            CoreEvent::InitialStateLoaded(_) => {
                let RecoveryStage::AwaitingInitialState { generation, .. } = self.stage else {
                    return RecoveryEventDisposition::DropStale;
                };
                if unaccepted_in_backpressure {
                    self.stale_initial_to_drain = self.stale_initial_to_drain.saturating_sub(1);
                    return RecoveryEventDisposition::DropStale;
                }
                if self.stale_initial_to_drain > 0 {
                    self.stale_initial_to_drain -= 1;
                    if matches!(self.stage_command_state, StageCommandState::Accepted { .. })
                        && self.confirm_refetch_count < MAX_CONFIRM_REFETCHES_PER_STAGE
                    {
                        self.confirm_refetch_count = self.confirm_refetch_count.saturating_add(1);
                        self.stage_deadline = Some(Instant::now() + self.stage_timeout);
                        return RecoveryEventDisposition::DropAmbiguousAndRefetch(
                            RecoveryCommand {
                                generation,
                                target: RecoveryTarget::InitialSnapshot,
                                command: UiCommand::LoadInitialState {
                                    thread_page_size: DEFAULT_THREAD_SEARCH_PAGE_SIZE,
                                },
                            },
                        );
                    }
                    return RecoveryEventDisposition::DropStale;
                }
                RecoveryEventDisposition::Accept
            }
            CoreEvent::PinnedThreadsHydrated { threads } => {
                self.last_matched_hydrate_permit = None;
                self.last_accepted_hydrate_reconcile_ticket = None;
                self.last_hydrate_confirmed_absent_ids.clear();
                self.last_hydrate_followup_ids = None;
                self.last_recovery_hydrate_partial = false;
                self.last_recovery_hydrate_unconfirmed_exit = false;
                self.last_recovery_hydrate_absent_ids.clear();
                match self.stage {
                    RecoveryStage::AwaitingInitialState { .. } => {
                        // K02 + M03 + M04 cross-stage FIFO: while initial domain is isolated,
                        // prune strictly at most ONE front pre-`LoadInitialState` (`after_initial_cmd == false`)
                        // solicited batch that finished ahead of `InitialStateLoaded`, and drop
                        // without mutating model.
                        if threads.is_empty() {
                            if matches!(
                                self.accepted_in_flight_hydrate_batches.front(),
                                Some(InFlightHydrateBatch::Solicited {
                                    after_initial_cmd: false,
                                    ..
                                })
                            ) && let Some(InFlightHydrateBatch::Solicited { ticket, .. }) =
                                self.accepted_in_flight_hydrate_batches.pop_front()
                            {
                                self.remove_solicited_ticket_from_idle_queues(ticket);
                                self.solicited_followup_counts.remove(&ticket);
                            }
                        } else if threads.len() >= 2 {
                            if matches!(
                                self.accepted_in_flight_hydrate_batches.front(),
                                Some(InFlightHydrateBatch::Solicited {
                                    queried_ids,
                                    after_initial_cmd: false,
                                    ..
                                }) if Self::batch_can_produce_threads(queried_ids, threads)
                            ) && let Some(InFlightHydrateBatch::Solicited { ticket, .. }) =
                                self.accepted_in_flight_hydrate_batches.pop_front()
                            {
                                self.remove_solicited_ticket_from_idle_queues(ticket);
                                self.solicited_followup_counts.remove(&ticket);
                            }
                        } else {
                            let single_id = threads[0].id.as_str();
                            if matches!(
                                self.accepted_in_flight_hydrate_batches.front(),
                                Some(InFlightHydrateBatch::Solicited {
                                    queried_ids,
                                    after_initial_cmd: false,
                                    ..
                                }) if queried_ids.contains(single_id)
                            ) && let Some(InFlightHydrateBatch::Solicited { ticket, .. }) =
                                self.accepted_in_flight_hydrate_batches.pop_front()
                            {
                                self.remove_solicited_ticket_from_idle_queues(ticket);
                                self.solicited_followup_counts.remove(&ticket);
                            }
                        }
                        return RecoveryEventDisposition::DropStale;
                    }
                    RecoveryStage::AwaitingActiveThreadReload { .. } => {
                        // K02 + M03 + M04 cross-stage FIFO: settle strictly ONE front `Solicited`
                        // hydrate batch whose reply arrives while waiting on active-thread reload!
                        if threads.is_empty() {
                            if matches!(
                                self.accepted_in_flight_hydrate_batches.front(),
                                Some(InFlightHydrateBatch::Solicited { .. })
                            ) && let Some(InFlightHydrateBatch::Solicited {
                                ticket,
                                queried_ids,
                                ..
                            }) = self.accepted_in_flight_hydrate_batches.pop_front()
                            {
                                self.settle_solicited_batch_empty(ticket, queried_ids);
                                return RecoveryEventDisposition::Accept;
                            }
                            return RecoveryEventDisposition::DropStale;
                        }
                        if threads.len() >= 2 {
                            let front_can_produce = self
                                .accepted_in_flight_hydrate_batches
                                .front()
                                .is_some_and(|b| match b {
                                    InFlightHydrateBatch::Solicited { queried_ids, .. } => {
                                        Self::batch_can_produce_threads(queried_ids, threads)
                                    }
                                    InFlightHydrateBatch::Recovery { .. } => false,
                                });
                            if !front_can_produce
                                && let Some(pos) = self
                                    .ambiguous_single_popped_batches
                                    .iter()
                                    .position(|(owner, q)| {
                                        matches!(owner, AmbiguousBatchOwner::Solicited { .. })
                                            && Self::batch_can_produce_threads(q, threads)
                                    })
                                && let Some((AmbiguousBatchOwner::Solicited { ticket }, prev_q)) =
                                    self.ambiguous_single_popped_batches.remove(pos)
                            {
                                self.settle_solicited_batch_multi(ticket, prev_q, threads);
                                return RecoveryEventDisposition::Accept;
                            }
                            if matches!(
                                self.accepted_in_flight_hydrate_batches.front(),
                                Some(InFlightHydrateBatch::Solicited { .. })
                            ) && let Some(InFlightHydrateBatch::Solicited {
                                ticket,
                                queried_ids,
                                ..
                            }) = self.accepted_in_flight_hydrate_batches.pop_front()
                            {
                                self.settle_solicited_batch_multi(ticket, queried_ids, threads);
                                return RecoveryEventDisposition::Accept;
                            }
                            return RecoveryEventDisposition::DropStale;
                        }
                        // Rule C (`len == 1`, single `[X]`):
                        let single_id = threads[0].id.as_str();
                        if matches!(
                            self.accepted_in_flight_hydrate_batches.front(),
                            Some(InFlightHydrateBatch::Solicited { queried_ids, .. })
                                if queried_ids.contains(single_id)
                        ) && let Some(InFlightHydrateBatch::Solicited {
                            ticket,
                            queried_ids,
                            ..
                        }) = self.accepted_in_flight_hydrate_batches.pop_front()
                        {
                            self.settle_solicited_batch_single(ticket, queried_ids, single_id);
                            return RecoveryEventDisposition::Accept;
                        }
                        let later_solicited_mentions_x = self
                            .accepted_in_flight_hydrate_batches
                            .iter()
                            .skip(1)
                            .any(|b| {
                                matches!(
                                    b,
                                    InFlightHydrateBatch::Solicited { queried_ids, .. }
                                        if queried_ids.contains(single_id)
                                )
                            });
                        if later_solicited_mentions_x {
                            return RecoveryEventDisposition::Accept;
                        }
                        return RecoveryEventDisposition::DropStale;
                    }
                    RecoveryStage::AwaitingPinnedHydration { .. } => {}
                    RecoveryStage::Idle => return RecoveryEventDisposition::DropStale,
                }
                let RecoveryStage::AwaitingPinnedHydration { generation, .. } = self.stage else {
                    return RecoveryEventDisposition::DropStale;
                };

                // M02 + M03 + M04: strict Core FIFO single-batch ownership during `AwaitingPinnedHydration`.
                // 1. If the FIFO front is an already-accepted `Solicited` batch (e.g. accepted
                //    after `LoadInitialState` and ahead of `Recovery`), settle strictly that front
                //    `Solicited` batch even while the new `Recovery` chunk is still backpressured,
                //    WITHOUT touching `expected_recovery_hydrate_ids` or any queued `Recovery` batch!
                let front_is_solicited = matches!(
                    self.accepted_in_flight_hydrate_batches.front(),
                    Some(InFlightHydrateBatch::Solicited { .. })
                );

                // Rule A (`len == 0`): 100% physical FIFO front reply.
                if threads.is_empty() {
                    if front_is_solicited
                        && let Some(InFlightHydrateBatch::Solicited {
                            ticket,
                            queried_ids,
                            ..
                        }) = self.accepted_in_flight_hydrate_batches.pop_front()
                    {
                        self.settle_solicited_batch_empty(ticket, queried_ids);
                        self.last_recovery_hydrate_partial = true;
                        return RecoveryEventDisposition::Accept;
                    }
                    if unaccepted_in_backpressure {
                        self.stale_hydrate_to_drain = self.stale_hydrate_to_drain.saturating_sub(1);
                        return RecoveryEventDisposition::DropStale;
                    }
                    if self.stale_hydrate_to_drain > 0 {
                        self.stale_hydrate_to_drain -= 1;
                        if matches!(self.stage_command_state, StageCommandState::Accepted { .. })
                            && self.confirm_refetch_count < MAX_CONFIRM_REFETCHES_PER_STAGE
                        {
                            let hydrate_ids: Vec<String> =
                                if !self.expected_recovery_hydrate_ids.is_empty() {
                                    self.expected_recovery_hydrate_ids
                                        .iter()
                                        .take(MAX_CORE_HYDRATE_ROOT_BATCH)
                                        .cloned()
                                        .collect()
                                } else {
                                    collect_local_hydration_ids(prefs)
                                        .into_iter()
                                        .take(MAX_CORE_HYDRATE_ROOT_BATCH)
                                        .collect()
                                };
                            if !hydrate_ids.is_empty() {
                                self.pending_dispatch_recovery_hydrate_batches
                                    .push_back((generation, hydrate_ids.iter().cloned().collect()));
                                self.confirm_refetch_count =
                                    self.confirm_refetch_count.saturating_add(1);
                                self.stage_deadline = Some(Instant::now() + self.stage_timeout);
                                return RecoveryEventDisposition::DropAmbiguousAndRefetch(
                                    RecoveryCommand {
                                        generation,
                                        target: RecoveryTarget::PinnedHydration,
                                        command: UiCommand::HydratePinnedThreads {
                                            thread_ids: hydrate_ids,
                                        },
                                    },
                                );
                            }
                        }
                        return RecoveryEventDisposition::DropStale;
                    }
                    let front_batch =
                        self.accepted_in_flight_hydrate_batches
                            .pop_front()
                            .or_else(|| {
                                self.pending_dispatch_recovery_hydrate_batches
                                    .pop_front()
                                    .map(|(g, queried_ids)| InFlightHydrateBatch::Recovery {
                                        generation: g,
                                        queried_ids,
                                    })
                            });
                    return match front_batch {
                        Some(InFlightHydrateBatch::Solicited {
                            ticket,
                            queried_ids,
                            ..
                        }) => {
                            self.settle_solicited_batch_empty(ticket, queried_ids);
                            self.last_recovery_hydrate_partial = true;
                            RecoveryEventDisposition::Accept
                        }
                        Some(InFlightHydrateBatch::Recovery { queried_ids, .. }) => {
                            let confirmed_batch: Vec<String> = self
                                .expected_recovery_hydrate_ids
                                .iter()
                                .filter(|id| queried_ids.contains(*id))
                                .cloned()
                                .collect();
                            for id in confirmed_batch {
                                self.expected_recovery_hydrate_ids.remove(&id);
                                self.requested_recovery_hydrate_ids.remove(&id);
                                self.accumulated_recovery_absent_ids.push(id);
                            }
                            if self.expected_recovery_hydrate_ids.is_empty() {
                                self.last_recovery_hydrate_absent_ids =
                                    std::mem::take(&mut self.accumulated_recovery_absent_ids);
                                self.last_recovery_hydrate_partial = false;
                            } else {
                                self.last_recovery_hydrate_partial = true;
                            }
                            RecoveryEventDisposition::Accept
                        }
                        None => RecoveryEventDisposition::DropStale,
                    };
                }

                // Rule B (`len >= 2`): 100% excludes single-item delegation summaries; strictly
                // settles ONE physical batch (ambiguous previously-popped multi-root batch when
                // front cannot produce `threads`, otherwise FIFO front ONLY — NEVER consuming a
                // trailing overlapping `Solicited` or `Recovery` batch!).
                if threads.len() >= 2 {
                    let front_can_produce = self
                        .accepted_in_flight_hydrate_batches
                        .front()
                        .map(|b| match b {
                            InFlightHydrateBatch::Recovery { queried_ids, .. }
                            | InFlightHydrateBatch::Solicited { queried_ids, .. } => {
                                Self::batch_can_produce_threads(queried_ids, threads)
                            }
                        })
                        .or_else(|| {
                            self.pending_dispatch_recovery_hydrate_batches
                                .front()
                                .map(|(_, q)| Self::batch_can_produce_threads(q, threads))
                        })
                        .unwrap_or(false);
                    if !front_can_produce {
                        let recovery_ready =
                            !unaccepted_in_backpressure && self.stale_hydrate_to_drain == 0;
                        if let Some(pos) =
                            self.ambiguous_single_popped_batches
                                .iter()
                                .position(|(owner, q)| {
                                    let owner_ok = match owner {
                                        AmbiguousBatchOwner::Solicited { .. } => true,
                                        AmbiguousBatchOwner::Recovery { generation: g } => {
                                            recovery_ready && *g == generation
                                        }
                                    };
                                    owner_ok && Self::batch_can_produce_threads(q, threads)
                                })
                            && let Some((owner, prev_q)) =
                                self.ambiguous_single_popped_batches.remove(pos)
                        {
                            match owner {
                                AmbiguousBatchOwner::Solicited { ticket } => {
                                    self.settle_solicited_batch_multi(ticket, prev_q, threads);
                                    self.last_recovery_hydrate_partial = true;
                                }
                                AmbiguousBatchOwner::Recovery { .. } => {
                                    self.apply_recovery_hydrated_threads(generation, threads);
                                }
                            }
                            return RecoveryEventDisposition::Accept;
                        }
                    }
                    if front_is_solicited
                        && front_can_produce
                        && let Some(InFlightHydrateBatch::Solicited {
                            ticket,
                            queried_ids,
                            ..
                        }) = self.accepted_in_flight_hydrate_batches.pop_front()
                    {
                        self.settle_solicited_batch_multi(ticket, queried_ids, threads);
                        self.last_recovery_hydrate_partial = true;
                        return RecoveryEventDisposition::Accept;
                    }
                    if unaccepted_in_backpressure {
                        self.stale_hydrate_to_drain = self.stale_hydrate_to_drain.saturating_sub(1);
                        return RecoveryEventDisposition::DropStale;
                    }
                    if self.stale_hydrate_to_drain > 0 {
                        self.stale_hydrate_to_drain -= 1;
                        if matches!(self.stage_command_state, StageCommandState::Accepted { .. })
                            && self.confirm_refetch_count < MAX_CONFIRM_REFETCHES_PER_STAGE
                        {
                            let hydrate_ids: Vec<String> =
                                if !self.expected_recovery_hydrate_ids.is_empty() {
                                    self.expected_recovery_hydrate_ids
                                        .iter()
                                        .take(MAX_CORE_HYDRATE_ROOT_BATCH)
                                        .cloned()
                                        .collect()
                                } else {
                                    collect_local_hydration_ids(prefs)
                                        .into_iter()
                                        .take(MAX_CORE_HYDRATE_ROOT_BATCH)
                                        .collect()
                                };
                            if !hydrate_ids.is_empty() {
                                self.pending_dispatch_recovery_hydrate_batches
                                    .push_back((generation, hydrate_ids.iter().cloned().collect()));
                                self.confirm_refetch_count =
                                    self.confirm_refetch_count.saturating_add(1);
                                self.stage_deadline = Some(Instant::now() + self.stage_timeout);
                                return RecoveryEventDisposition::DropAmbiguousAndRefetch(
                                    RecoveryCommand {
                                        generation,
                                        target: RecoveryTarget::PinnedHydration,
                                        command: UiCommand::HydratePinnedThreads {
                                            thread_ids: hydrate_ids,
                                        },
                                    },
                                );
                            }
                        }
                        return RecoveryEventDisposition::DropStale;
                    }
                    let front_batch =
                        self.accepted_in_flight_hydrate_batches
                            .pop_front()
                            .or_else(|| {
                                self.pending_dispatch_recovery_hydrate_batches
                                    .pop_front()
                                    .map(|(g, queried_ids)| InFlightHydrateBatch::Recovery {
                                        generation: g,
                                        queried_ids,
                                    })
                            });
                    return match front_batch {
                        Some(InFlightHydrateBatch::Solicited {
                            ticket,
                            queried_ids,
                            ..
                        }) => {
                            self.settle_solicited_batch_multi(ticket, queried_ids, threads);
                            self.last_recovery_hydrate_partial = true;
                            RecoveryEventDisposition::Accept
                        }
                        Some(InFlightHydrateBatch::Recovery { .. }) => {
                            self.apply_recovery_hydrated_threads(generation, threads);
                            RecoveryEventDisposition::Accept
                        }
                        None => {
                            let intersects_recovery = threads.iter().any(|t| {
                                self.requested_recovery_hydrate_ids.contains(&t.id)
                                    || self.expected_recovery_hydrate_ids.contains(&t.id)
                            });
                            if !intersects_recovery {
                                RecoveryEventDisposition::DropStale
                            } else {
                                self.apply_recovery_hydrated_threads(generation, threads);
                                RecoveryEventDisposition::Accept
                            }
                        }
                    };
                }

                // Rule C (`len == 1`, single `[X]`):
                let single_id = threads[0].id.as_str();
                // Rule C2 for `Solicited` front: strictly pop front even if `Recovery` is unaccepted.
                if matches!(
                    self.accepted_in_flight_hydrate_batches.front(),
                    Some(InFlightHydrateBatch::Solicited { queried_ids, .. })
                        if queried_ids.contains(single_id)
                ) && let Some(InFlightHydrateBatch::Solicited {
                    ticket,
                    queried_ids,
                    ..
                }) = self.accepted_in_flight_hydrate_batches.pop_front()
                {
                    self.settle_solicited_batch_single(ticket, queried_ids, single_id);
                    self.last_recovery_hydrate_partial = true;
                    return RecoveryEventDisposition::Accept;
                }

                // Rule C1 check when `front` is `Solicited` and `single_id ∉ front.queried_ids`:
                // 0 batches popped! If `single_id` is a recovery target (and recovery is ready),
                // deduct from expected; if mentioned by a later `Solicited` batch, refresh model
                // only (`pump_matched == None`); otherwise `DropStale`!
                if front_is_solicited {
                    let in_recovery_targets =
                        self.expected_recovery_hydrate_ids.contains(single_id)
                            || self.requested_recovery_hydrate_ids.contains(single_id);
                    if in_recovery_targets
                        && !unaccepted_in_backpressure
                        && self.stale_hydrate_to_drain == 0
                    {
                        self.apply_recovery_hydrated_threads(generation, threads);
                        return RecoveryEventDisposition::Accept;
                    }
                    let later_solicited_mentions_x = self
                        .accepted_in_flight_hydrate_batches
                        .iter()
                        .skip(1)
                        .any(|b| {
                            matches!(
                                b,
                                InFlightHydrateBatch::Solicited { queried_ids, .. }
                                    if queried_ids.contains(single_id)
                            )
                        });
                    if later_solicited_mentions_x {
                        self.last_recovery_hydrate_partial = true;
                        return RecoveryEventDisposition::Accept;
                    }
                    return RecoveryEventDisposition::DropStale;
                }

                // Front is `Recovery` (or empty fallback to `pending_dispatch_recovery_hydrate_batches`).
                if unaccepted_in_backpressure {
                    self.stale_hydrate_to_drain = self.stale_hydrate_to_drain.saturating_sub(1);
                    return RecoveryEventDisposition::DropStale;
                }
                if self.stale_hydrate_to_drain > 0 {
                    self.stale_hydrate_to_drain -= 1;
                    if matches!(self.stage_command_state, StageCommandState::Accepted { .. })
                        && self.confirm_refetch_count < MAX_CONFIRM_REFETCHES_PER_STAGE
                    {
                        let hydrate_ids: Vec<String> =
                            if !self.expected_recovery_hydrate_ids.is_empty() {
                                self.expected_recovery_hydrate_ids
                                    .iter()
                                    .take(MAX_CORE_HYDRATE_ROOT_BATCH)
                                    .cloned()
                                    .collect()
                            } else {
                                collect_local_hydration_ids(prefs)
                                    .into_iter()
                                    .take(MAX_CORE_HYDRATE_ROOT_BATCH)
                                    .collect()
                            };
                        if !hydrate_ids.is_empty() {
                            self.pending_dispatch_recovery_hydrate_batches
                                .push_back((generation, hydrate_ids.iter().cloned().collect()));
                            self.confirm_refetch_count =
                                self.confirm_refetch_count.saturating_add(1);
                            self.stage_deadline = Some(Instant::now() + self.stage_timeout);
                            return RecoveryEventDisposition::DropAmbiguousAndRefetch(
                                RecoveryCommand {
                                    generation,
                                    target: RecoveryTarget::PinnedHydration,
                                    command: UiCommand::HydratePinnedThreads {
                                        thread_ids: hydrate_ids,
                                    },
                                },
                            );
                        }
                    }
                    return RecoveryEventDisposition::DropStale;
                }

                let accepted_front_matches_recovery = matches!(
                    self.accepted_in_flight_hydrate_batches.front(),
                    Some(InFlightHydrateBatch::Recovery { queried_ids, .. })
                        if queried_ids.contains(single_id)
                );
                let pending_front_matches_recovery =
                    self.accepted_in_flight_hydrate_batches.is_empty()
                        && self
                            .pending_dispatch_recovery_hydrate_batches
                            .front()
                            .is_some_and(|(_, queried_ids)| queried_ids.contains(single_id));

                // Rule C2 for `Recovery` front: strictly pop front 1 batch!
                if accepted_front_matches_recovery {
                    if let Some(InFlightHydrateBatch::Recovery {
                        generation: g,
                        queried_ids,
                    }) = self.accepted_in_flight_hydrate_batches.pop_front()
                    {
                        self.record_ambiguous_single_popped_batch(
                            AmbiguousBatchOwner::Recovery { generation: g },
                            queried_ids,
                        );
                    }
                    self.apply_recovery_hydrated_threads(generation, threads);
                    return RecoveryEventDisposition::Accept;
                }
                if pending_front_matches_recovery {
                    if let Some((g, queried_ids)) =
                        self.pending_dispatch_recovery_hydrate_batches.pop_front()
                    {
                        self.record_ambiguous_single_popped_batch(
                            AmbiguousBatchOwner::Recovery { generation: g },
                            queried_ids,
                        );
                    }
                    self.apply_recovery_hydrated_threads(generation, threads);
                    return RecoveryEventDisposition::Accept;
                }

                // Rule C1: `[X]` is NOT in front `Recovery` batch's `queried_ids` -> 100% bypass
                // delegation summary! Pop 0 batches!
                if self.expected_recovery_hydrate_ids.contains(single_id)
                    || self.requested_recovery_hydrate_ids.contains(single_id)
                {
                    self.apply_recovery_hydrated_threads(generation, threads);
                    return RecoveryEventDisposition::Accept;
                }
                let later_solicited_mentions_x =
                    self.accepted_in_flight_hydrate_batches.iter().any(|b| {
                        matches!(
                            b,
                            InFlightHydrateBatch::Solicited { queried_ids, .. }
                                if queried_ids.contains(single_id)
                        )
                    });
                if later_solicited_mentions_x {
                    self.last_recovery_hydrate_partial = true;
                    return RecoveryEventDisposition::Accept;
                }
                RecoveryEventDisposition::DropStale
            }
            CoreEvent::ThreadSelected { thread, .. } => {
                let active_reload = match &self.stage {
                    RecoveryStage::AwaitingActiveThreadReload {
                        generation,
                        target_local_thread,
                        target_local_seq,
                        target_remote,
                    } => Some((
                        *generation,
                        target_remote.is_none()
                            && target_local_thread.as_deref() == Some(thread.id.as_str()),
                        *target_local_seq,
                    )),
                    _ => None,
                };
                if let Some((generation, matches_expected, target_local_seq)) = active_reload {
                    if !matches_expected {
                        let _ = decrement_stale_count(&mut self.stale_local_to_drain, &thread.id);
                        return RecoveryEventDisposition::DropStale;
                    }
                    if unaccepted_in_backpressure {
                        let _ = decrement_stale_count(&mut self.stale_local_to_drain, &thread.id);
                        return RecoveryEventDisposition::DropStale;
                    }
                    if decrement_stale_count(&mut self.stale_local_to_drain, &thread.id) {
                        if matches!(self.stage_command_state, StageCommandState::Accepted { .. })
                            && self.confirm_refetch_count < MAX_CONFIRM_REFETCHES_PER_STAGE
                        {
                            self.confirm_refetch_count =
                                self.confirm_refetch_count.saturating_add(1);
                            self.stage_deadline = Some(Instant::now() + self.stage_timeout);
                            return RecoveryEventDisposition::DropAmbiguousAndRefetch(
                                RecoveryCommand {
                                    generation,
                                    target: RecoveryTarget::LocalThread(thread.id.clone()),
                                    command: build_local_select_command(
                                        thread.id.clone(),
                                        target_local_seq,
                                    ),
                                },
                            );
                        }
                        return RecoveryEventDisposition::DropStale;
                    }
                    return RecoveryEventDisposition::Accept;
                }
                if decrement_stale_count(&mut self.stale_local_to_drain, &thread.id) {
                    return RecoveryEventDisposition::DropStale;
                }
                RecoveryEventDisposition::Accept
            }
            CoreEvent::RemoteThreadOpened {
                host_id, thread, ..
            } => {
                let remote_key = (host_id.clone(), thread.thread_id.clone());
                let active_reload = match &self.stage {
                    RecoveryStage::AwaitingActiveThreadReload {
                        generation,
                        target_remote,
                        ..
                    } => {
                        let matched_sw = target_remote.as_ref().and_then(|(h, t, sw)| {
                            (h == host_id && t == &thread.thread_id).then(|| sw.clone())
                        });
                        Some((*generation, matched_sw))
                    }
                    _ => None,
                };
                if let Some((generation, matched_sw)) = active_reload {
                    let Some(shared_ws) = matched_sw else {
                        let _ = decrement_stale_count(&mut self.stale_remote_to_drain, &remote_key);
                        return RecoveryEventDisposition::DropStale;
                    };
                    if unaccepted_in_backpressure {
                        let _ = decrement_stale_count(&mut self.stale_remote_to_drain, &remote_key);
                        return RecoveryEventDisposition::DropStale;
                    }
                    // R2-05 (Core monotonic stream-generation guarantee — scoped strictly to
                    // `OpenRemoteThread` recovery streams): Core's
                    // `crates/core/src/command/remote_views.rs:945-947` drops any earlier remote
                    // open signal once a newer `OpenRemoteThread` generation is active
                    // (`if active_gen != Some(generation) { return; }`), so real Core strictly
                    // prevents a Gen1 `RemoteThreadOpened` from arriving AFTER Gen2's fresh
                    // `RemoteThreadOpened`. Bounding ambiguity with `DropAmbiguousAndRefetch`
                    // therefore deterministically converges both when Gen1 was dropped in `Lagged`
                    // and when Gen1 arrived ahead of Gen2.
                    //
                    // Note (R-205e P2-8): this `active_gen` ordering guarantee applies ONLY to
                    // `OpenRemoteThread` recovery stream generations; it does NOT apply to
                    // `CreateRemoteThread` completion callbacks invoking `dispatch_open_remote_thread`
                    // (`crates/core/src/command/driver.rs:622-635`), which are guarded independently
                    // by `R2-03`'s `tainted_at_creation` + `unresolved_expired_remote_creates`.
                    if decrement_stale_count(&mut self.stale_remote_to_drain, &remote_key) {
                        if matches!(self.stage_command_state, StageCommandState::Accepted { .. })
                            && self.confirm_refetch_count < MAX_CONFIRM_REFETCHES_PER_STAGE
                        {
                            self.confirm_refetch_count =
                                self.confirm_refetch_count.saturating_add(1);
                            self.stage_deadline = Some(Instant::now() + self.stage_timeout);
                            return RecoveryEventDisposition::DropAmbiguousAndRefetch(
                                RecoveryCommand {
                                    generation,
                                    target: RecoveryTarget::RemoteThread {
                                        host_id: host_id.clone(),
                                        thread_id: thread.thread_id.clone(),
                                    },
                                    command: UiCommand::OpenRemoteThread {
                                        host_id: host_id.clone(),
                                        thread_id: thread.thread_id.clone(),
                                        shared_workspace_id: shared_ws,
                                        tail_limit: DEFAULT_TRANSCRIPT_PAGE_SIZE,
                                        stream_queue_capacity: None,
                                    },
                                },
                            );
                        }
                        return RecoveryEventDisposition::DropStale;
                    }
                    return RecoveryEventDisposition::Accept;
                }
                if decrement_stale_count(&mut self.stale_remote_to_drain, &remote_key) {
                    return RecoveryEventDisposition::DropStale;
                }
                RecoveryEventDisposition::Accept
            }
            _ => RecoveryEventDisposition::Accept,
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
        active_local_seq: Option<i64>,
        active_remote_thread: Option<(String, String, Option<String>)>,
        metrics: &mut PumpMetrics,
    ) -> RecoveryCommand {
        self.begin_resync_at(
            missed_from_seq,
            active_local_thread,
            active_local_seq,
            active_remote_thread,
            metrics,
            Instant::now(),
        )
    }

    /// Starts a new recovery generation anchored at `now` so stage deadlines are deterministic (`R2-05`).
    pub fn begin_resync_at(
        &mut self,
        missed_from_seq: Option<u64>,
        active_local_thread: Option<String>,
        active_local_seq: Option<i64>,
        active_remote_thread: Option<(String, String, Option<String>)>,
        metrics: &mut PumpMetrics,
        now: Instant,
    ) -> RecoveryCommand {
        self.note_superseded_in_flight(true);
        self.generation = self.generation.saturating_add(1);
        metrics.resync_generation = self.generation;
        self.last_missed_from_seq = missed_from_seq;
        self.last_error = None;
        self.initial_domain_isolated = true;
        self.isolated_local_thread = active_local_thread.clone();
        self.isolated_remote_thread = active_remote_thread
            .as_ref()
            .map(|(h, t, _)| (h.clone(), t.clone()));
        let effective_local_seq = if active_local_thread.is_some() && active_remote_thread.is_none()
        {
            active_local_seq
        } else {
            None
        };
        self.pending_local_thread = active_local_thread;
        self.pending_local_seq = effective_local_seq;
        self.pending_remote_thread = active_remote_thread;
        self.stage_command_state = StageCommandState::PendingDispatch;
        self.confirm_refetch_count = 0;
        self.block_unsolicited_idle_initial = true;
        self.block_unsolicited_idle_hydrate = true;
        self.block_unsolicited_idle_local_reload = None;
        self.idle_extra_local_reload_to_drain = None;
        self.block_unsolicited_idle_remote_reload = None;
        self.clear_solicited_idle_hydrate_tickets();
        self.expected_recovery_hydrate_ids.clear();
        self.requested_recovery_hydrate_ids.clear();
        self.pending_dispatch_recovery_hydrate_batches.clear();
        self.accepted_in_flight_hydrate_batches.clear();
        self.ambiguous_single_popped_batches.clear();
        self.accumulated_recovery_absent_ids.clear();
        self.recovery_hydrate_partial_refetch_count = 0;
        self.last_recovery_hydrate_partial = false;
        self.last_recovery_hydrate_unconfirmed_exit = false;
        self.last_recovery_hydrate_absent_ids.clear();
        self.last_hydrate_confirmed_absent_ids.clear();
        self.last_hydrate_followup_ids = None;
        self.recovery_started_at = Some(now);
        self.stage_deadline = Some(now + self.stage_timeout);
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
        self.stage_command_state = StageCommandState::PendingDispatch;
        self.confirm_refetch_count = 0;
        // R2-05 FIFO proof: Core executes local `SelectThread` and `LoadInitialState` synchronously
        // in strict FIFO order on the single command loop. Once Gen N's confirmed fresh
        // `InitialStateLoaded` arrives, every `< N` local `SelectThread` has already finished
        // (delivered earlier or dropped in `Lagged`), so `stale_local_to_drain` is provably empty.
        // Remote `stale_remote_to_drain` is NEVER cleared here because remote RPC is asynchronous!
        self.stale_local_to_drain.clear();
        self.stale_hydrate_to_drain = 0;
        let stale_pre_initial_tickets: Vec<u64> = self
            .accepted_in_flight_hydrate_batches
            .iter()
            .filter_map(|b| match b {
                InFlightHydrateBatch::Solicited {
                    ticket,
                    after_initial_cmd: false,
                    ..
                } => Some(*ticket),
                _ => None,
            })
            .collect();
        for &ticket in &stale_pre_initial_tickets {
            self.remove_solicited_ticket_from_idle_queues(ticket);
        }
        let hydrate_ids = collect_local_hydration_ids(prefs);
        self.pending_dispatch_recovery_hydrate_batches.clear();
        // K02 cross-stage FIFO: preserve any `Solicited` hydrate accepted AFTER `LoadInitialState`
        // was accepted by Core (`after_initial_cmd == true`), because its Core reply is guaranteed
        // to arrive AFTER `InitialStateLoaded` and ahead of newly dispatched recovery chunks!
        self.accepted_in_flight_hydrate_batches.retain(|b| {
            matches!(
                b,
                InFlightHydrateBatch::Solicited {
                    after_initial_cmd: true,
                    ..
                }
            )
        });
        self.ambiguous_single_popped_batches.retain(|(owner, _)| {
            matches!(owner, AmbiguousBatchOwner::Solicited { ticket }
                if !stale_pre_initial_tickets.contains(ticket))
        });
        self.accumulated_recovery_absent_ids.clear();
        self.recovery_hydrate_partial_refetch_count = 0;
        self.last_recovery_hydrate_partial = false;
        self.last_recovery_hydrate_unconfirmed_exit = false;
        self.last_recovery_hydrate_absent_ids.clear();
        if !hydrate_ids.is_empty() {
            self.expected_recovery_hydrate_ids = hydrate_ids.iter().cloned().collect();
            let first_batch: Vec<String> = hydrate_ids
                .into_iter()
                .take(MAX_CORE_HYDRATE_ROOT_BATCH)
                .collect();
            let first_batch_set: BTreeSet<String> = first_batch.iter().cloned().collect();
            self.pending_dispatch_recovery_hydrate_batches
                .push_back((generation, first_batch_set.clone()));
            self.requested_recovery_hydrate_ids = first_batch_set
                .union(&self.expected_recovery_hydrate_ids)
                .cloned()
                .collect();
            self.stage_deadline = Some(Instant::now() + self.stage_timeout);
            self.stage = RecoveryStage::AwaitingPinnedHydration {
                generation,
                missed_from_seq,
            };
            return Some(RecoveryCommand {
                generation,
                target: RecoveryTarget::PinnedHydration,
                command: UiCommand::HydratePinnedThreads {
                    thread_ids: first_batch,
                },
            });
        }
        self.expected_recovery_hydrate_ids.clear();
        self.requested_recovery_hydrate_ids.clear();
        self.advance_to_active_thread_reload(generation)
    }

    /// Advances single-flight recovery once `CoreEvent::PinnedThreadsHydrated` arrives for the
    /// active `generation` (`G03`, `I02`: emits bounded `<= 256` chunk/refetch for remaining
    /// uncovered targets instead of prematurely leaving `AwaitingPinnedHydration`).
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
        if self.last_recovery_hydrate_partial {
            self.last_recovery_hydrate_partial = false;
            self.stage_deadline = Some(Instant::now() + self.stage_timeout);
            // K02: if an accepted or pending-dispatch recovery hydration batch already covers
            // remaining expected roots, wait for it instead of emitting a duplicate chunk!
            if self.has_in_flight_recovery_hydrate_covering_expected(generation) {
                return None;
            }
            if !self
                .accepted_in_flight_hydrate_batches
                .iter()
                .any(|b| matches!(b, InFlightHydrateBatch::Recovery { .. }))
            {
                self.stage_command_state = StageCommandState::PendingDispatch;
            }
            let next_batch: Vec<String> = self
                .expected_recovery_hydrate_ids
                .iter()
                .take(MAX_CORE_HYDRATE_ROOT_BATCH)
                .cloned()
                .collect();
            self.requested_recovery_hydrate_ids = self.expected_recovery_hydrate_ids.clone();
            if !next_batch.is_empty() {
                self.pending_dispatch_recovery_hydrate_batches
                    .push_back((generation, next_batch.iter().cloned().collect()));
                return Some(RecoveryCommand {
                    generation,
                    target: RecoveryTarget::PinnedHydration,
                    command: UiCommand::HydratePinnedThreads {
                        thread_ids: next_batch,
                    },
                });
            }
        }
        self.expected_recovery_hydrate_ids.clear();
        self.requested_recovery_hydrate_ids.clear();
        self.pending_dispatch_recovery_hydrate_batches.clear();
        self.accepted_in_flight_hydrate_batches
            .retain(|b| matches!(b, InFlightHydrateBatch::Solicited { .. }));
        self.ambiguous_single_popped_batches
            .retain(|(owner, _)| matches!(owner, AmbiguousBatchOwner::Solicited { .. }));
        self.accumulated_recovery_absent_ids.clear();
        self.recovery_hydrate_partial_refetch_count = 0;
        self.last_recovery_hydrate_partial = false;
        self.last_recovery_hydrate_unconfirmed_exit = false;
        self.stage_command_state = StageCommandState::PendingDispatch;
        self.confirm_refetch_count = 0;
        self.advance_to_active_thread_reload(generation)
    }

    fn advance_to_active_thread_reload(&mut self, generation: u64) -> Option<RecoveryCommand> {
        self.stage_command_state = StageCommandState::PendingDispatch;
        self.confirm_refetch_count = 0;
        if let Some((host_id, thread_id, shared_ws)) = self.pending_remote_thread.clone() {
            self.stage_deadline = Some(Instant::now() + self.stage_timeout);
            self.stage = RecoveryStage::AwaitingActiveThreadReload {
                generation,
                target_local_thread: None,
                target_local_seq: None,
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
            let target_local_seq = self.pending_local_seq;
            self.stage_deadline = Some(Instant::now() + self.stage_timeout);
            self.stage = RecoveryStage::AwaitingActiveThreadReload {
                generation,
                target_local_thread: Some(thread_id.clone()),
                target_local_seq,
                target_remote: None,
            };
            return Some(RecoveryCommand {
                generation,
                target: RecoveryTarget::LocalThread(thread_id.clone()),
                command: build_local_select_command(thread_id, target_local_seq),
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
            ..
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
            // R2-04 / R2-05: if more than one local select/confirmation command was accepted in
            // this stage, track the extra in-flight replies (`count - 1`) so they cannot overwrite
            // subsequent pagination or selections after transitioning to `Idle`.
            let extra_local = match self.stage_command_state {
                StageCommandState::Accepted { count } if count > 1 => {
                    local_id.map(|id| (id.to_owned(), count - 1))
                }
                _ => None,
            };
            self.finish_recovery();
            self.idle_extra_local_reload_to_drain = extra_local;
            true
        } else {
            false
        }
    }

    /// Checks whether the active recovery stage has exceeded its bounded deadline and, if so,
    /// exits isolation via `RecoveryTimeout` (`R2-05`).
    pub fn check_stage_timeout(&mut self, now: Instant) -> Option<String> {
        if !self.is_recovering() {
            return None;
        }
        let deadline = self.stage_deadline?;
        if now < deadline {
            return None;
        }
        let stage_label = match &self.stage {
            RecoveryStage::Idle => return None,
            RecoveryStage::AwaitingInitialState { .. } => "等待初始快照超时",
            RecoveryStage::AwaitingPinnedHydration { .. } => "等待置顶/标签补页超时",
            RecoveryStage::AwaitingActiveThreadReload { .. } => "等待活动会话重载超时",
        };
        self.on_recovery_failure("RecoveryTimeout", stage_label)
    }

    /// Exits isolation on snapshot/hydration/reload failure, real Core remote error formats
    /// (`OpenRemoteThread(host/tid)`, `RemoteThreadStream(host/tid)`), backpressure exhaustion,
    /// disconnect, or stage timeout (`F4`, `R2-05`).
    ///
    /// Unrelated host/thread errors NEVER prematurely lift isolation for the active recovery target.
    pub fn on_recovery_failure(&mut self, operation: &str, message: &str) -> Option<String> {
        if !self.is_recovering() {
            return None;
        }
        let (base_op, target_arg) = parse_operation_and_target(operation);

        let matches_stage = match base_op {
            "RecoveryTimeout" | "CoreDisconnected" | "RecoveryRetryExhausted" => true,
            "LoadInitialState" => matches!(self.stage, RecoveryStage::AwaitingInitialState { .. }),
            "HydratePinnedThreads" => {
                matches!(self.stage, RecoveryStage::AwaitingPinnedHydration { .. })
            }
            "SelectThread" | "SelectThreadAtSeq" => {
                if let RecoveryStage::AwaitingActiveThreadReload {
                    target_local_thread: Some(expected_local),
                    ..
                } = &self.stage
                {
                    target_arg.is_none_or(|arg| arg == expected_local)
                } else {
                    false
                }
            }
            "OpenRemoteThread" | "RemoteThreadStream" => {
                if let RecoveryStage::AwaitingActiveThreadReload {
                    target_remote: Some((exp_host, exp_tid, _)),
                    ..
                } = &self.stage
                {
                    match target_arg {
                        Some(arg) => {
                            let expected_pair = format!("{exp_host}/{exp_tid}");
                            arg == expected_pair
                        }
                        None => true,
                    }
                } else {
                    false
                }
            }
            _ => false,
        };

        if !matches_stage {
            return None;
        }
        let err = format!("同步恢复失败（{operation}）：{message}");
        self.last_error = Some(err.clone());
        let abandoned_local = match &self.stage {
            RecoveryStage::AwaitingActiveThreadReload {
                target_local_thread,
                ..
            } if matches!(self.stage_command_state, StageCommandState::Accepted { .. }) => {
                target_local_thread.clone()
            }
            _ => None,
        };
        let abandoned_remote = match &self.stage {
            RecoveryStage::AwaitingActiveThreadReload { target_remote, .. }
                if matches!(self.stage_command_state, StageCommandState::Accepted { .. }) =>
            {
                target_remote
                    .as_ref()
                    .map(|(h, t, _)| (h.clone(), t.clone()))
            }
            _ => None,
        };
        self.finish_recovery();
        if base_op == "CoreDisconnected" {
            self.clear_solicited_idle_hydrate_tickets();
        }
        self.block_unsolicited_idle_local_reload = abandoned_local;
        self.block_unsolicited_idle_remote_reload = abandoned_remote;
        Some(err)
    }

    fn finish_recovery(&mut self) {
        self.stage = RecoveryStage::Idle;
        self.initial_domain_isolated = false;
        self.isolated_local_thread = None;
        self.isolated_remote_thread = None;
        self.pending_local_thread = None;
        self.pending_local_seq = None;
        self.pending_remote_thread = None;
        self.stage_command_state = StageCommandState::PendingDispatch;
        self.confirm_refetch_count = 0;
        self.block_unsolicited_idle_initial = true;
        self.block_unsolicited_idle_hydrate = true;
        self.block_unsolicited_idle_local_reload = None;
        self.idle_extra_local_reload_to_drain = None;
        self.block_unsolicited_idle_remote_reload = None;
        self.last_finished_recovery_started_at = self.recovery_started_at.take();
        self.stage_deadline = None;
        // P2-02: always clear stale drain counters on recovery completion/failure so an
        // unreturned earlier response can never swallow a subsequent valid snapshot or open.
        self.stale_initial_to_drain = 0;
        self.stale_hydrate_to_drain = 0;
        self.stale_local_to_drain.clear();
        self.stale_remote_to_drain.clear();
        self.expected_recovery_hydrate_ids.clear();
        self.requested_recovery_hydrate_ids.clear();
        self.pending_dispatch_recovery_hydrate_batches.clear();
        self.accepted_in_flight_hydrate_batches
            .retain(|b| matches!(b, InFlightHydrateBatch::Solicited { .. }));
        self.ambiguous_single_popped_batches
            .retain(|(owner, _)| matches!(owner, AmbiguousBatchOwner::Solicited { .. }));
        self.accumulated_recovery_absent_ids.clear();
        self.recovery_hydrate_partial_refetch_count = 0;
        self.last_recovery_hydrate_partial = false;
        self.last_recovery_hydrate_unconfirmed_exit = false;
        self.last_recovery_hydrate_absent_ids.clear();
    }
}

fn decrement_stale_count<K: Ord>(map: &mut BTreeMap<K, usize>, key: &K) -> bool {
    let Some(count) = map.get_mut(key) else {
        return false;
    };
    if *count <= 1 {
        map.remove(key);
    } else {
        *count -= 1;
    }
    true
}

/// Parses Core error operation strings such as `"OpenRemoteThread(peer-a/thr-1)"` or
/// `"RemoteThreadStream(peer-a/thr-1)"` into `("OpenRemoteThread", Some("peer-a/thr-1"))` (`R2-05`).
pub fn parse_operation_and_target(operation: &str) -> (&str, Option<&str>) {
    let trimmed = operation.trim();
    if let Some((prefix, rest)) = trimmed.split_once('(')
        && let Some(inner) = rest.strip_suffix(')')
    {
        return (prefix.trim(), Some(inner.trim()));
    }
    (trimmed, None)
}
