//! Centralized fine-grained NSH Signal Store (`WO-200 §6.4`, `F1`–`F7`).
//!
//! Shared across both visible windows (`workbench` and `settings`) via `provide_context(Rc<UiStore>)`.
//! Only `bridge::reducer` and `bridge::dispatch` write to `model`; views read fine-grained
//! signals, per-row [`RowSlot`] revisions, [`TransientPayloads`], and read-only [`selectors`].

pub mod rows;
pub mod selectors;
pub mod signals;

use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque};
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

use nsh_core::element::desktop::WindowRef;
use nsh_core::prelude::*;
use workbench_core::command::{CoreHandle, UiCommand};
use workbench_core::delegation::DelegationRecord;
use workbench_core::layout::{LayoutState, RightPanelTab, WindowChromeMode};
use workbench_core::model::{
    CodexRateLimitsSnapshot, DraftAnnotation, HarnessKind, LocalSessionImportItem,
    LocalSessionImportOutcome, LocalSessionScanSummary, PendingInteractionRef,
    ThreadReferenceExcerpt, ThreadRunState, ThreadSearchPage, TranscriptPage, WorkbenchStore,
};
use workbench_core::peer::{IssuedPairingCode, PeerPermissionGrant, RemoteDirEntry};
use workbench_core::theme::ThemeMode;
use workbench_core::watch::WatchdogAlertEntry;

use crate::bridge::recovery::{PumpMetrics, RecoveryCommandMeta};
use crate::contracts::ports::{
    ComposerDraftBridgePort, ComposerExtraSnapshot, PageOutcomeBus, PreflightCancelBus,
};
use crate::contracts::{
    CompositePreflightReviewPort, DraftMutationResult, EventObserverRegistry, FilesSubTab,
    FocusRegionConsumerRegistry, IntentHandlerRegistry, NarrowSidebarOverlayPort, PageConsumer,
    PreflightRevalidateNotice, PreflightRevalidateRegistry, PreflightReviewOutcome,
    PreflightReviewPort, ReviewSubTab, RightPanelRoute, SearchConsumer, SessionSubTab,
    SettingsCloseInterceptorRegistry, is_diff_annotation,
};
use crate::shell::esc_stack::{BlockingModalState, EscStackState};
use crate::shell::session_tabs::SessionTabsState;
use crate::shell::shortcuts::ShellShortcutGuard;
use crate::theme::{
    FocusRingRegistry, ToastController, UiPreferences, current_ui_preferences,
    preferences::update_ui_preferences_if_changed,
};
use crate::window::{SettingsOpenCoordinator, TrayCommand};

pub use rows::{Origin, RowKey, RowSlot, RowStore};
pub use selectors::{
    ComposerAgyModeSnapshot, ComposerLongSessionSnapshot, ComposerUsageMetricsSnapshot,
    RightPanelBadgeSnapshot, SidebarSummarySnapshot, TopbarSummarySnapshot,
    select_composer_agy_mode, select_composer_long_session, select_composer_usage_metrics,
    select_right_panel_badges, select_sidebar_summary, select_topbar_summary,
};
pub use signals::{ActiveThreadSignal, DirtyFlags, DomainSignals};

/// Transient `/btw` side-explain stream tracked independently from main transcript prose.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct BtwStreamState {
    pub request_id: String,
    pub thread_id: String,
    pub content: String,
    pub finished: bool,
    pub ok: bool,
    pub error: Option<String>,
}

/// Preserved payload for `CoreEvent::PermissionedPairingCodeGenerated` (`215`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PermissionedPairingCodePayload {
    pub invite_id: String,
    pub code: String,
    pub expires_at_ms: i64,
    pub grant_digest: String,
}

/// Preserved payload for `CoreEvent::RemoteWorkspaceDirLoaded` (`211`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemoteWorkspaceDirSnapshot {
    pub host_id: String,
    pub shared_workspace_id: String,
    pub relative_path: String,
    pub entries: Vec<RemoteDirEntry>,
}

/// Preserved payload for `CoreEvent::RemoteWorkspaceFileLoaded` (`211`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemoteWorkspaceFileSnapshot {
    pub host_id: String,
    pub shared_workspace_id: String,
    pub relative_path: String,
    pub content: String,
    pub total_bytes: u64,
    pub truncated: bool,
    pub is_binary: bool,
}

/// Preserved payload for `CoreEvent::NextPromptsReady` (`208`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NextPromptsSnapshot {
    pub thread_id: String,
    pub user_item_id: String,
    pub user_item_seq: i64,
    pub candidates: Vec<String>,
}

/// Preserved import summary for `CoreEvent::LocalSessionsImported` (`213`, `P2-4`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LocalSessionsImportSummary {
    pub imported_count: usize,
    pub skipped_duplicate_count: usize,
    pub failed_count: usize,
    pub errors: Vec<String>,
}

/// Preserved payload for `CoreEvent::RemoteDelegationsReconciled` (`206`, `P2-4`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemoteDelegationsReconciledSnapshot {
    pub host_id: String,
    pub updated: Vec<DelegationRecord>,
}

/// Records the pre/post state of a thread run-state transition for `208` queue auto-dequeue (`F2`, `Prep-A`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ThreadTransitionRecord {
    pub host_id: Option<String>,
    pub thread_id: String,
    pub prev_running: bool,
    pub prev_state: ThreadRunState,
    pub next_state: ThreadRunState,
    pub was_user_stop: bool,
}

/// Ownership metadata for one `SearchThreads` request (`F4`, `R2-04`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ActiveSearchRequest {
    pub consumer: SearchConsumer,
    pub query: String,
    pub inbox_only: bool,
    pub page: usize,
    pub page_size: usize,
    pub generation: u64,
}

/// Consumer-isolated single-flight coordinator for `SearchThreads` (`R2-04`).
///
/// Because `CoreEvent::SearchResults` carries no generic request ID, at most ONE accepted search
/// stays `in_flight` while `pending_dispatch` tracks an unaccepted command waiting for channel
/// capacity in `pending_backpressure`, and each consumer (`Sidebar` vs `Palette`) maintains its
/// own independent generation and queued latest request.
#[derive(Debug, Clone, Default)]
pub struct SearchCoordinatorState {
    pub sidebar_generation: u64,
    pub palette_generation: u64,
    /// Confirmed accepted by Core and currently awaiting `CoreEvent::SearchResults`.
    pub in_flight: Option<ActiveSearchRequest>,
    /// Currently waiting in `pending_backpressure` for Core channel capacity (NOT yet accepted).
    pub pending_dispatch: Option<ActiveSearchRequest>,
    pub queued_sidebar: Option<ActiveSearchRequest>,
    pub queued_palette: Option<ActiveSearchRequest>,
    /// FIFO snapshot fence armed on `SubscriberFrame::Lagged` until the confirmed post-Lagged
    /// `InitialStateLoaded` arrives (drops pre-Lagged replies/errors and holds queued successors,
    /// `R2-04`).
    pub lagged_fence_until_initial_snapshot: bool,
    /// Remains `true` when recovery aborts (e.g. timeout/error) without ever receiving a confirmed
    /// post-`Lagged` `InitialStateLoaded` on an unbroken live channel (`R2-04`): prevents late
    /// pre-`Lagged` replies still sitting in Core's queue from claiming freshly issued reads until
    /// a confirmed `InitialStateLoaded` arrives or transport disconnects/resets.
    pub unconfirmed_live_channel_lag: bool,
    /// True when `last_error` currently holds the transient `Lagged` read-fence notice (replaces
    /// fragile substring matching on localized notice text, `R3 P2-5`).
    pub fence_notice_active: bool,
    /// Observable error message recorded when retries exhaust or transport disconnects.
    pub last_error: Option<String>,
}

impl SearchCoordinatorState {
    pub fn is_read_isolated(&self) -> bool {
        self.lagged_fence_until_initial_snapshot || self.unconfirmed_live_channel_lag
    }
    pub fn current_generation(&self, consumer: SearchConsumer) -> u64 {
        match consumer {
            SearchConsumer::Sidebar => self.sidebar_generation,
            SearchConsumer::Palette => self.palette_generation,
        }
    }

    pub fn bump_generation(&mut self, consumer: SearchConsumer) -> u64 {
        let slot = match consumer {
            SearchConsumer::Sidebar => &mut self.sidebar_generation,
            SearchConsumer::Palette => &mut self.palette_generation,
        };
        *slot = slot.saturating_add(1);
        *slot
    }

    pub fn invalidate_consumer(&mut self, consumer: SearchConsumer) {
        let _ = self.bump_generation(consumer);
        match consumer {
            SearchConsumer::Sidebar => self.queued_sidebar = None,
            SearchConsumer::Palette => self.queued_palette = None,
        }
    }

    pub fn is_busy(&self) -> bool {
        self.in_flight.is_some() || self.pending_dispatch.is_some()
    }

    pub fn has_pending_work(&self) -> bool {
        self.is_busy() || self.queued_sidebar.is_some() || self.queued_palette.is_some()
    }

    pub fn consumer_has_pending_work(&self, consumer: SearchConsumer) -> bool {
        self.in_flight
            .as_ref()
            .is_some_and(|req| req.consumer == consumer)
            || self
                .pending_dispatch
                .as_ref()
                .is_some_and(|req| req.consumer == consumer)
            || match consumer {
                SearchConsumer::Sidebar => self.queued_sidebar.is_some(),
                SearchConsumer::Palette => self.queued_palette.is_some(),
            }
    }

    pub fn clear_all_with_error(&mut self, reason: impl Into<String>) -> bool {
        let had_work = self.has_pending_work();
        let was_fenced = self.lagged_fence_until_initial_snapshot;
        let had_fence_notice = self.fence_notice_active;
        self.in_flight = None;
        self.pending_dispatch = None;
        self.queued_sidebar = None;
        self.queued_palette = None;
        self.lagged_fence_until_initial_snapshot = false;
        self.unconfirmed_live_channel_lag = false;
        self.fence_notice_active = false;
        let mut cleared_fence_notice = false;
        if had_work {
            self.last_error = Some(reason.into());
        } else if was_fenced && had_fence_notice {
            self.last_error = None;
            cleared_fence_notice = true;
        }
        had_work || cleared_fence_notice
    }

    /// Fails and clears all pending/queued work on a non-disconnect recovery abort (such as
    /// timeout) while preserving [`Self::unconfirmed_live_channel_lag`] if no confirmed
    /// `InitialStateLoaded` was received on this live channel (`R2-04`).
    pub fn clear_work_on_unconfirmed_abort(&mut self, reason: impl Into<String>) -> bool {
        let had_work = self.has_pending_work();
        let was_fenced = self.lagged_fence_until_initial_snapshot;
        let had_fence_notice = self.fence_notice_active;
        self.in_flight = None;
        self.pending_dispatch = None;
        self.queued_sidebar = None;
        self.queued_palette = None;
        self.lagged_fence_until_initial_snapshot = false;
        if was_fenced {
            self.unconfirmed_live_channel_lag = true;
        }
        self.fence_notice_active = false;
        let mut cleared_fence_notice = false;
        if had_work {
            self.last_error = Some(reason.into());
        } else if was_fenced && had_fence_notice {
            self.last_error = None;
            cleared_fence_notice = true;
        }
        had_work || cleared_fence_notice
    }

    pub fn take_next_queued(&mut self) -> Option<ActiveSearchRequest> {
        if let Some(req) = self.queued_palette.take()
            && req.generation == self.palette_generation
        {
            return Some(req);
        }
        if let Some(req) = self.queued_sidebar.take()
            && req.generation == self.sidebar_generation
        {
            return Some(req);
        }
        None
    }
}

/// Direction of a transcript history page request (`R2-04`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PageDirection {
    Older,
    Newer,
}

/// Ownership metadata for one transcript history page request (`F4`, `R2-04`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ActivePageRequest {
    pub consumer: PageConsumer,
    pub host_id: Option<String>,
    pub thread_id: String,
    pub direction: PageDirection,
    pub cursor_seq: i64,
    pub limit: usize,
    pub until_seq: Option<i64>,
    pub generation: u64,
}

/// Consumer-isolated single-flight coordinator for transcript pagination (`R2-04`).
///
/// Serializes requests sharing the same reply event type (`OlderTranscriptPageLoaded`, including
/// `LoadTranscriptUntilSeq`, vs `NewerTranscriptPageLoaded`) with independent per-`(consumer,
/// direction)` generations so `Older` and `Newer` requests on the same consumer never invalidate
/// each other, and `Transcript` and `LibraryInspector` never cross-contaminate each other's buffers.
#[derive(Debug, Clone, Default)]
pub struct PageCoordinatorState {
    pub transcript_older_generation: u64,
    pub transcript_newer_generation: u64,
    pub inspector_older_generation: u64,
    pub inspector_newer_generation: u64,
    /// Minimum still-valid generation per `(consumer, direction)` (`B01`): advanced ONLY on
    /// explicit invalidation (`invalidate_consumer`, `Lagged` drop, disconnect, recovery abort)
    /// so enqueueing another thread's page request never invalidates an already in-flight request!
    pub transcript_older_min_valid_gen: u64,
    pub transcript_newer_min_valid_gen: u64,
    pub inspector_older_min_valid_gen: u64,
    pub inspector_newer_min_valid_gen: u64,
    /// Confirmed accepted by Core and currently awaiting `OlderTranscriptPageLoaded`.
    pub older_in_flight: Option<ActivePageRequest>,
    /// Currently waiting in `pending_backpressure` for Core channel capacity (NOT yet accepted).
    pub older_pending_dispatch: Option<ActivePageRequest>,
    /// Confirmed accepted by Core and currently awaiting `NewerTranscriptPageLoaded`.
    pub newer_in_flight: Option<ActivePageRequest>,
    /// Currently waiting in `pending_backpressure` for Core channel capacity (NOT yet accepted).
    pub newer_pending_dispatch: Option<ActivePageRequest>,
    pub queued_older_transcript: Option<ActivePageRequest>,
    pub queued_older_inspector: Option<ActivePageRequest>,
    pub queued_newer_transcript: Option<ActivePageRequest>,
    pub queued_newer_inspector: Option<ActivePageRequest>,
    /// FIFO overflow queues preserving multi-thread concurrent page requests without overwriting
    /// queued head slots (`B01`).
    pub extra_queued_older_transcript: VecDeque<ActivePageRequest>,
    pub extra_queued_older_inspector: VecDeque<ActivePageRequest>,
    pub extra_queued_newer_transcript: VecDeque<ActivePageRequest>,
    pub extra_queued_newer_inspector: VecDeque<ActivePageRequest>,
    /// Remote `LoadRemoteTranscriptPage` requests confirmed accepted by Core, paired with their
    /// `shared_workspace_id` (`B01` / `B02`).
    pub remote_in_flight_pages: VecDeque<(ActivePageRequest, Option<String>)>,
    /// Remote `LoadRemoteTranscriptPage` requests awaiting Core channel capacity (`B01` / `B02`).
    pub remote_pending_dispatch_pages: VecDeque<(ActivePageRequest, Option<String>)>,
    /// Strictly single-flight per-`(host_id, thread_id)` FIFO queue for additional remote page
    /// requests waiting behind an active remote slot (`C01`).
    pub remote_queued_pages: VecDeque<(ActivePageRequest, Option<String>)>,
    /// Count of Core-accepted remote page tasks abandoned on a still-live channel (e.g. view
    /// switch/close/reopen or `Lagged`) whose late reply or error may still arrive (`C01`).
    pub abandoned_remote_in_flight_counts: HashMap<(String, String), usize>,
    /// Generations of currently in-flight remote page requests that already emitted their single
    /// bounded idempotent confirmation read after an ambiguous late error (`C01`).
    pub remote_disambiguation_retried: HashSet<u64>,
    /// Full `(host_id, thread_id, direction, generation)` keys of remote page requests that
    /// already emitted their single bounded confirmation read (`E02`, `R-213i #1`).
    pub remote_disambiguation_keys: HashSet<(String, String, PageDirection, u64)>,
    /// Keys of remote page requests currently sitting in `remote_pending_dispatch_pages` awaiting
    /// confirmation-read dispatch/acceptance (`E02`).
    pub remote_disambiguating_pending_gens: HashSet<(String, String, PageDirection, u64)>,
    /// Count of accepted confirmation reads per `(host_id, thread_id)` whose duplicate twin reply
    /// may still arrive after the original request settles (`E02`).
    pub remote_duplicate_twin_counts: HashMap<(String, String), usize>,
    /// Bounded per-`(host_id, thread_id)` set of remote transcript item sequences received from
    /// isolated out-of-window / non-adjacent late history pages that must be shielded from
    /// contaminating `WorkbenchStore`'s contiguous cursor bounds until pagination reaches their
    /// adjacent boundary (`I01`).
    pub isolated_remote_history_seqs: HashMap<(String, String), BTreeSet<i64>>,
    /// Bounded per-active-remote-slot `(host_id, thread_id, direction, cursor_seq, generation)`
    /// set of transcript item sequences newly landed into `ui.model` by a non-paginated
    /// `RemoteThreadResynced` snapshot (`Reconnected` / `Lagged`) while that slot was in flight
    /// (`M01`: prevents the slot's genuine page reply from being misclassified as `duplicate_noop`).
    remote_slot_prefilled_seqs: HashMap<(String, String, PageDirection, i64, u64), BTreeSet<i64>>,
    /// Set to `true` when `bridge::reducer::reduce` isolated/suppressed the current frame's page
    /// reply or pagination error without emitting a terminal `PageOutcomeNotice` (`E03`).
    pub last_page_event_isolated: bool,
    /// Authoritative local workspace/worktree scope recorded when each local page request was
    /// allocated, preventing cross-root deduplication after worktree/workspace migration (`C02`).
    pub request_workspace_scopes: HashMap<(PageConsumer, PageDirection, u64), Option<String>>,
    /// Individual local page request generations invalidated explicitly (e.g. workspace root
    /// migration while in-flight) without rewriting queued successors' original generations (`C02`).
    pub invalidated_generations: HashSet<(PageConsumer, PageDirection, u64)>,
    /// FIFO snapshot fence armed on `SubscriberFrame::Lagged` until the confirmed post-Lagged
    /// `InitialStateLoaded` arrives (drops pre-Lagged overlapping/empty/reverse pages and errors
    /// and holds queued successors, `R2-04`).
    pub lagged_fence_until_initial_snapshot: bool,
    /// Remains `true` when recovery aborts (e.g. timeout/error) without ever receiving a confirmed
    /// post-`Lagged` `InitialStateLoaded` on an unbroken live channel (`R2-04`): prevents late
    /// pre-`Lagged` pages (even with matching `latest_seq < cursor_seq`) from hijacking new slots
    /// until a confirmed `InitialStateLoaded` arrives or transport disconnects/resets.
    pub unconfirmed_live_channel_lag: bool,
    /// Local thread whose active transcript tail is still awaiting reload during
    /// `AwaitingPinnedHydration` or `AwaitingActiveThreadReload` (`R2-04`): holds
    /// `PageConsumer::Transcript` pagination for this thread until `ThreadSelected(T)` lands and
    /// recovery reaches `Idle`, so `ThreadSelected(T)` can never overwrite an already-consumed page.
    pub deferred_until_active_reload_thread: Option<String>,
    /// True when `last_error` currently holds the transient `Lagged` read-fence notice (replaces
    /// fragile substring matching on localized notice text, `R3 P2-5`).
    pub fence_notice_active: bool,
    /// Observable error message recorded when retries exhaust or transport disconnects.
    pub last_error: Option<String>,
}

impl PageCoordinatorState {
    pub fn is_read_isolated(&self) -> bool {
        self.lagged_fence_until_initial_snapshot || self.unconfirmed_live_channel_lag
    }

    pub fn is_transcript_deferred(&self, thread_id: &str) -> bool {
        self.deferred_until_active_reload_thread.as_deref() == Some(thread_id)
    }

    pub fn has_pending_work(&self) -> bool {
        self.older_in_flight.is_some()
            || self.older_pending_dispatch.is_some()
            || self.newer_in_flight.is_some()
            || self.newer_pending_dispatch.is_some()
            || self.queued_older_transcript.is_some()
            || self.queued_older_inspector.is_some()
            || self.queued_newer_transcript.is_some()
            || self.queued_newer_inspector.is_some()
            || !self.extra_queued_older_transcript.is_empty()
            || !self.extra_queued_older_inspector.is_empty()
            || !self.extra_queued_newer_transcript.is_empty()
            || !self.extra_queued_newer_inspector.is_empty()
            || !self.remote_in_flight_pages.is_empty()
            || !self.remote_pending_dispatch_pages.is_empty()
            || !self.remote_queued_pages.is_empty()
    }

    pub fn min_valid_generation(&self, consumer: PageConsumer, direction: PageDirection) -> u64 {
        match (consumer, direction) {
            (PageConsumer::Transcript, PageDirection::Older) => self.transcript_older_min_valid_gen,
            (PageConsumer::Transcript, PageDirection::Newer) => self.transcript_newer_min_valid_gen,
            (PageConsumer::LibraryInspector, PageDirection::Older) => {
                self.inspector_older_min_valid_gen
            }
            (PageConsumer::LibraryInspector, PageDirection::Newer) => {
                self.inspector_newer_min_valid_gen
            }
        }
    }

    pub fn set_min_valid_generation(
        &mut self,
        consumer: PageConsumer,
        direction: PageDirection,
        min_gen: u64,
    ) {
        let slot = match (consumer, direction) {
            (PageConsumer::Transcript, PageDirection::Older) => {
                &mut self.transcript_older_min_valid_gen
            }
            (PageConsumer::Transcript, PageDirection::Newer) => {
                &mut self.transcript_newer_min_valid_gen
            }
            (PageConsumer::LibraryInspector, PageDirection::Older) => {
                &mut self.inspector_older_min_valid_gen
            }
            (PageConsumer::LibraryInspector, PageDirection::Newer) => {
                &mut self.inspector_newer_min_valid_gen
            }
        };
        if min_gen > *slot {
            *slot = min_gen;
        }
    }

    /// Returns `true` when `generation` belongs to the still-valid range `[min_valid_gen, current]`
    /// for `(consumer, direction)` and has not been explicitly invalidated (`B01`, `C02`).
    pub fn is_generation_valid(
        &self,
        consumer: PageConsumer,
        direction: PageDirection,
        generation: u64,
    ) -> bool {
        let current = self.current_generation(consumer, direction);
        let min_valid = self.min_valid_generation(consumer, direction);
        generation > 0
            && generation >= min_valid
            && generation <= current
            && !self
                .invalidated_generations
                .contains(&(consumer, direction, generation))
    }

    pub fn record_request_scope(&mut self, req: &ActivePageRequest, scope: Option<String>) {
        if req.host_id.is_none() {
            self.request_workspace_scopes
                .insert((req.consumer, req.direction, req.generation), scope);
        }
    }

    pub fn remove_request_tracking(
        &mut self,
        consumer: PageConsumer,
        direction: PageDirection,
        generation: u64,
    ) {
        let key = (consumer, direction, generation);
        self.request_workspace_scopes.remove(&key);
        self.invalidated_generations.remove(&key);
    }

    /// Records an explicitly invalidated local page generation while enforcing a strict 256-entry
    /// cap by evicting the oldest generation for the same `(consumer, direction)` first (`H10`, `J11`).
    pub fn record_invalidated_generation(
        &mut self,
        consumer: PageConsumer,
        direction: PageDirection,
        generation: u64,
    ) {
        const MAX_INVALIDATED_GENERATIONS: usize = 256;
        let inserted = (consumer, direction, generation);
        self.invalidated_generations.insert(inserted);
        while self.invalidated_generations.len() > MAX_INVALIDATED_GENERATIONS {
            let victim = self
                .invalidated_generations
                .iter()
                .filter(|key| {
                    **key != inserted
                        && key.0 == consumer
                        && key.1 == direction
                        && key.2 < generation
                })
                .min_by_key(|(_, _, g)| *g)
                .copied()
                .or_else(|| {
                    self.invalidated_generations
                        .iter()
                        .filter(|key| **key != inserted && key.2 < generation)
                        .min_by_key(|(_, _, g)| *g)
                        .copied()
                })
                .or_else(|| {
                    self.invalidated_generations
                        .iter()
                        .filter(|key| **key != inserted && key.0 == consumer && key.1 == direction)
                        .min_by_key(|(_, _, g)| *g)
                        .copied()
                })
                .or_else(|| {
                    self.invalidated_generations
                        .iter()
                        .filter(|key| **key != inserted)
                        .min_by_key(|(_, _, g)| *g)
                        .copied()
                });
            if let Some(key) = victim {
                self.invalidated_generations.remove(&key);
            } else {
                break;
            }
        }
    }

    fn request_matches_scope(&self, req: &ActivePageRequest, current_scope: Option<&str>) -> bool {
        if req.host_id.is_some() {
            return true;
        }
        let key = (req.consumer, req.direction, req.generation);
        if self.invalidated_generations.contains(&key) {
            return false;
        }
        match self.request_workspace_scopes.get(&key) {
            Some(recorded) => recorded.as_deref() == current_scope,
            None => true,
        }
    }

    /// Invalidates any active local requests for `(consumer, thread_id, direction)` whose recorded
    /// workspace/worktree scope differs from `current_scope` (`C02`).
    pub fn invalidate_mismatched_workspace_root_requests(
        &mut self,
        consumer: PageConsumer,
        thread_id: &str,
        direction: PageDirection,
        current_scope: Option<&str>,
    ) -> (Vec<u64>, Vec<ActivePageRequest>) {
        let mut cancelled_pending_gens = Vec::new();
        let mut cancelled_reqs = Vec::new();
        let scope_mismatches =
            |scopes: &HashMap<(PageConsumer, PageDirection, u64), Option<String>>,
             req: &ActivePageRequest| {
                req.consumer == consumer
                    && req.host_id.is_none()
                    && req.thread_id == thread_id
                    && req.direction == direction
                    && scopes
                        .get(&(req.consumer, req.direction, req.generation))
                        .is_some_and(|recorded| recorded.as_deref() != current_scope)
            };

        let in_flight_slot = match direction {
            PageDirection::Older => &self.older_in_flight,
            PageDirection::Newer => &self.newer_in_flight,
        };
        if let Some(req) = in_flight_slot.as_ref()
            && scope_mismatches(&self.request_workspace_scopes, req)
        {
            let (c, d, g) = (req.consumer, req.direction, req.generation);
            self.record_invalidated_generation(c, d, g);
        }

        let pending_mismatch = match direction {
            PageDirection::Older => self
                .older_pending_dispatch
                .as_ref()
                .is_some_and(|req| scope_mismatches(&self.request_workspace_scopes, req)),
            PageDirection::Newer => self
                .newer_pending_dispatch
                .as_ref()
                .is_some_and(|req| scope_mismatches(&self.request_workspace_scopes, req)),
        };
        if pending_mismatch {
            let removed = match direction {
                PageDirection::Older => self.older_pending_dispatch.take(),
                PageDirection::Newer => self.newer_pending_dispatch.take(),
            };
            if let Some(req) = removed {
                self.remove_request_tracking(req.consumer, req.direction, req.generation);
                cancelled_pending_gens.push(req.generation);
                cancelled_reqs.push(req);
            }
        }

        let head_mismatch = match (direction, consumer) {
            (PageDirection::Older, PageConsumer::Transcript) => self
                .queued_older_transcript
                .as_ref()
                .is_some_and(|req| scope_mismatches(&self.request_workspace_scopes, req)),
            (PageDirection::Older, PageConsumer::LibraryInspector) => self
                .queued_older_inspector
                .as_ref()
                .is_some_and(|req| scope_mismatches(&self.request_workspace_scopes, req)),
            (PageDirection::Newer, PageConsumer::Transcript) => self
                .queued_newer_transcript
                .as_ref()
                .is_some_and(|req| scope_mismatches(&self.request_workspace_scopes, req)),
            (PageDirection::Newer, PageConsumer::LibraryInspector) => self
                .queued_newer_inspector
                .as_ref()
                .is_some_and(|req| scope_mismatches(&self.request_workspace_scopes, req)),
        };
        if head_mismatch {
            let (head, extra) = match (direction, consumer) {
                (PageDirection::Older, PageConsumer::Transcript) => (
                    &mut self.queued_older_transcript,
                    &mut self.extra_queued_older_transcript,
                ),
                (PageDirection::Older, PageConsumer::LibraryInspector) => (
                    &mut self.queued_older_inspector,
                    &mut self.extra_queued_older_inspector,
                ),
                (PageDirection::Newer, PageConsumer::Transcript) => (
                    &mut self.queued_newer_transcript,
                    &mut self.extra_queued_newer_transcript,
                ),
                (PageDirection::Newer, PageConsumer::LibraryInspector) => (
                    &mut self.queued_newer_inspector,
                    &mut self.extra_queued_newer_inspector,
                ),
            };
            if let Some(req) = head.take() {
                let key = (req.consumer, req.direction, req.generation);
                cancelled_reqs.push(req);
                *head = extra.pop_front();
                self.request_workspace_scopes.remove(&key);
                self.invalidated_generations.remove(&key);
            }
        }

        let extra_mismatched: Vec<ActivePageRequest> = {
            let scopes = &self.request_workspace_scopes;
            let extra = match (direction, consumer) {
                (PageDirection::Older, PageConsumer::Transcript) => {
                    &mut self.extra_queued_older_transcript
                }
                (PageDirection::Older, PageConsumer::LibraryInspector) => {
                    &mut self.extra_queued_older_inspector
                }
                (PageDirection::Newer, PageConsumer::Transcript) => {
                    &mut self.extra_queued_newer_transcript
                }
                (PageDirection::Newer, PageConsumer::LibraryInspector) => {
                    &mut self.extra_queued_newer_inspector
                }
            };
            let mut kept = VecDeque::with_capacity(extra.len());
            let mut removed = Vec::new();
            for req in extra.drain(..) {
                if scope_mismatches(scopes, &req) {
                    removed.push(req);
                } else {
                    kept.push_back(req);
                }
            }
            *extra = kept;
            removed
        };
        for req in extra_mismatched {
            self.remove_request_tracking(req.consumer, req.direction, req.generation);
            cancelled_reqs.push(req);
        }

        (cancelled_pending_gens, cancelled_reqs)
    }

    fn prune_remote_aux_maps(&mut self) {
        const MAX_REMOTE_AUX_TARGET_KEYS: usize = 32;
        if self.abandoned_remote_in_flight_counts.len() > MAX_REMOTE_AUX_TARGET_KEYS {
            let mut inactive: Vec<(String, String)> = self
                .abandoned_remote_in_flight_counts
                .keys()
                .filter(|(h, t)| {
                    !self.has_active_remote_slot_for(h, t)
                        && !self.remote_queued_pages.iter().any(|(r, _)| {
                            r.host_id.as_deref() == Some(h.as_str()) && r.thread_id == *t
                        })
                })
                .cloned()
                .collect();
            inactive.sort();
            let excess = self
                .abandoned_remote_in_flight_counts
                .len()
                .saturating_sub(MAX_REMOTE_AUX_TARGET_KEYS);
            for key in inactive.into_iter().take(excess) {
                self.abandoned_remote_in_flight_counts.remove(&key);
            }
            if self.abandoned_remote_in_flight_counts.len() > MAX_REMOTE_AUX_TARGET_KEYS {
                let mut all_keys: Vec<(String, String)> = self
                    .abandoned_remote_in_flight_counts
                    .keys()
                    .cloned()
                    .collect();
                all_keys.sort();
                let rem_excess = self
                    .abandoned_remote_in_flight_counts
                    .len()
                    .saturating_sub(MAX_REMOTE_AUX_TARGET_KEYS);
                for key in all_keys.into_iter().take(rem_excess) {
                    self.abandoned_remote_in_flight_counts.remove(&key);
                }
            }
        }
        if self.remote_duplicate_twin_counts.len() > MAX_REMOTE_AUX_TARGET_KEYS {
            let mut inactive: Vec<(String, String)> = self
                .remote_duplicate_twin_counts
                .keys()
                .filter(|(h, t)| {
                    !self.has_active_remote_slot_for(h, t)
                        && !self.remote_queued_pages.iter().any(|(r, _)| {
                            r.host_id.as_deref() == Some(h.as_str()) && r.thread_id == *t
                        })
                })
                .cloned()
                .collect();
            inactive.sort();
            let excess = self
                .remote_duplicate_twin_counts
                .len()
                .saturating_sub(MAX_REMOTE_AUX_TARGET_KEYS);
            for key in inactive.into_iter().take(excess) {
                self.remote_duplicate_twin_counts.remove(&key);
            }
            if self.remote_duplicate_twin_counts.len() > MAX_REMOTE_AUX_TARGET_KEYS {
                let mut all_keys: Vec<(String, String)> =
                    self.remote_duplicate_twin_counts.keys().cloned().collect();
                all_keys.sort();
                let rem_excess = self
                    .remote_duplicate_twin_counts
                    .len()
                    .saturating_sub(MAX_REMOTE_AUX_TARGET_KEYS);
                for key in all_keys.into_iter().take(rem_excess) {
                    self.remote_duplicate_twin_counts.remove(&key);
                }
            }
        }
        if self.isolated_remote_history_seqs.len() > MAX_REMOTE_AUX_TARGET_KEYS {
            let mut inactive: Vec<(String, String)> = self
                .isolated_remote_history_seqs
                .keys()
                .filter(|(h, t)| {
                    !self.has_active_remote_slot_for(h, t)
                        && !self.remote_queued_pages.iter().any(|(r, _)| {
                            r.host_id.as_deref() == Some(h.as_str()) && r.thread_id == *t
                        })
                })
                .cloned()
                .collect();
            inactive.sort();
            let excess = self
                .isolated_remote_history_seqs
                .len()
                .saturating_sub(MAX_REMOTE_AUX_TARGET_KEYS);
            for key in inactive.into_iter().take(excess) {
                self.isolated_remote_history_seqs.remove(&key);
            }
            if self.isolated_remote_history_seqs.len() > MAX_REMOTE_AUX_TARGET_KEYS {
                let mut all_keys: Vec<(String, String)> =
                    self.isolated_remote_history_seqs.keys().cloned().collect();
                all_keys.sort();
                let rem_excess = self
                    .isolated_remote_history_seqs
                    .len()
                    .saturating_sub(MAX_REMOTE_AUX_TARGET_KEYS);
                for key in all_keys.into_iter().take(rem_excess) {
                    self.isolated_remote_history_seqs.remove(&key);
                }
            }
        }
        if self.remote_slot_prefilled_seqs.len() > MAX_REMOTE_AUX_TARGET_KEYS {
            let mut inactive: Vec<(String, String, PageDirection, i64, u64)> = self
                .remote_slot_prefilled_seqs
                .keys()
                .filter(|(h, t, dir, cursor, generation)| {
                    !self.remote_in_flight_pages.iter().any(|(r, _)| {
                        r.host_id.as_deref() == Some(h.as_str())
                            && r.thread_id == *t
                            && r.direction == *dir
                            && r.cursor_seq == *cursor
                            && r.generation == *generation
                    }) && !self.remote_pending_dispatch_pages.iter().any(|(r, _)| {
                        r.host_id.as_deref() == Some(h.as_str())
                            && r.thread_id == *t
                            && r.direction == *dir
                            && r.cursor_seq == *cursor
                            && r.generation == *generation
                    })
                })
                .cloned()
                .collect();
            inactive.sort_by(|a, b| {
                a.0.cmp(&b.0)
                    .then_with(|| a.1.cmp(&b.1))
                    .then_with(|| a.4.cmp(&b.4))
                    .then_with(|| a.3.cmp(&b.3))
            });
            let excess = self
                .remote_slot_prefilled_seqs
                .len()
                .saturating_sub(MAX_REMOTE_AUX_TARGET_KEYS);
            for key in inactive.into_iter().take(excess) {
                self.remote_slot_prefilled_seqs.remove(&key);
            }
            if self.remote_slot_prefilled_seqs.len() > MAX_REMOTE_AUX_TARGET_KEYS {
                let mut all_keys: Vec<(String, String, PageDirection, i64, u64)> =
                    self.remote_slot_prefilled_seqs.keys().cloned().collect();
                all_keys.sort_by(|a, b| {
                    a.0.cmp(&b.0)
                        .then_with(|| a.1.cmp(&b.1))
                        .then_with(|| a.4.cmp(&b.4))
                        .then_with(|| a.3.cmp(&b.3))
                });
                let rem_excess = self
                    .remote_slot_prefilled_seqs
                    .len()
                    .saturating_sub(MAX_REMOTE_AUX_TARGET_KEYS);
                for key in all_keys.into_iter().take(rem_excess) {
                    self.remote_slot_prefilled_seqs.remove(&key);
                }
            }
        }
    }

    fn remote_slot_prefill_key(
        host_id: &str,
        thread_id: &str,
        req: &ActivePageRequest,
    ) -> (String, String, PageDirection, i64, u64) {
        (
            host_id.to_owned(),
            thread_id.to_owned(),
            req.direction,
            req.cursor_seq,
            req.generation,
        )
    }

    /// Records transcript item sequences newly landed into `ui.model` by a non-paginated
    /// `RemoteThreadResynced` snapshot (`Reconnected` / `Lagged`) on the target direction side of
    /// any active remote page slot for `(host_id, thread_id)` (`M01`, bounded to 4096 seqs/slot
    /// and 32 slots total).
    pub fn record_remote_slot_prefilled_seqs(
        &mut self,
        host_id: &str,
        thread_id: &str,
        newly_landed_seqs: &BTreeSet<i64>,
    ) {
        if newly_landed_seqs.is_empty() {
            return;
        }
        const MAX_PREFILLED_SEQS_PER_SLOT: usize = 4096;
        let mut active_reqs: Vec<ActivePageRequest> = Vec::new();
        if let Some((req, _)) = self.peek_remote_in_flight(host_id, thread_id) {
            active_reqs.push(req.clone());
        }
        if let Some((req, _)) = self.peek_remote_disambiguating_pending(host_id, thread_id)
            && !active_reqs.iter().any(|existing| {
                existing.direction == req.direction
                    && existing.cursor_seq == req.cursor_seq
                    && existing.generation == req.generation
            })
        {
            active_reqs.push(req.clone());
        }
        if active_reqs.is_empty() {
            return;
        }
        let mut recorded_any = false;
        for req in active_reqs {
            let mut directional = Vec::new();
            for &seq in newly_landed_seqs {
                let on_target_side = match req.direction {
                    PageDirection::Older => seq < req.cursor_seq,
                    PageDirection::Newer => seq > req.cursor_seq,
                };
                if on_target_side {
                    directional.push(seq);
                }
            }
            if directional.is_empty() {
                continue;
            }
            let key = Self::remote_slot_prefill_key(host_id, thread_id, &req);
            let set = self.remote_slot_prefilled_seqs.entry(key).or_default();
            for seq in directional {
                set.insert(seq);
            }
            while set.len() > MAX_PREFILLED_SEQS_PER_SLOT {
                match req.direction {
                    PageDirection::Older => {
                        let _ = set.pop_first();
                    }
                    PageDirection::Newer => {
                        let _ = set.pop_last();
                    }
                }
            }
            recorded_any = true;
        }
        if recorded_any {
            self.prune_remote_aux_maps();
        }
    }

    /// Returns a snapshot of non-paginated prefilled sequences recorded while `req` was active (`M01`).
    pub fn remote_slot_prefilled_seqs_for(
        &self,
        host_id: &str,
        thread_id: &str,
        req: &ActivePageRequest,
    ) -> BTreeSet<i64> {
        let key = Self::remote_slot_prefill_key(host_id, thread_id, req);
        self.remote_slot_prefilled_seqs
            .get(&key)
            .cloned()
            .unwrap_or_default()
    }

    /// Removes recorded prefilled sequences for one settled/drained remote page slot (`M01`).
    pub fn clear_remote_slot_prefilled_seqs_for_req(&mut self, req: &ActivePageRequest) {
        if let Some(ref h) = req.host_id {
            let key = Self::remote_slot_prefill_key(h, &req.thread_id, req);
            self.remote_slot_prefilled_seqs.remove(&key);
        }
    }

    /// Clears all recorded remote slot prefilled sequences (e.g. on `Lagged` reset, `M01`).
    pub fn clear_all_remote_slot_prefilled_seqs(&mut self) {
        self.remote_slot_prefilled_seqs.clear();
    }

    /// Records out-of-window remote history item sequences from an isolated non-adjacent page
    /// under a strict per-target cap of 4096 sequences and 32 targets (`I01`).
    pub fn record_isolated_remote_history_seqs(
        &mut self,
        host_id: &str,
        thread_id: &str,
        seqs: &[i64],
    ) {
        if seqs.is_empty() {
            return;
        }
        const MAX_ISOLATED_SEQS_PER_TARGET: usize = 4096;
        let set = self
            .isolated_remote_history_seqs
            .entry((host_id.to_owned(), thread_id.to_owned()))
            .or_default();
        for &seq in seqs {
            set.insert(seq);
        }
        while set.len() > MAX_ISOLATED_SEQS_PER_TARGET {
            let _ = set.pop_first();
        }
        self.prune_remote_aux_maps();
    }

    /// Returns a snapshot of currently shielded isolated remote history sequences for `(host_id, thread_id)` (`I01`).
    pub fn isolated_remote_history_seqs_for(
        &self,
        host_id: &str,
        thread_id: &str,
    ) -> BTreeSet<i64> {
        self.isolated_remote_history_seqs
            .iter()
            .find(|((h, t), _)| h == host_id && t == thread_id)
            .map(|(_, set)| set.clone())
            .unwrap_or_default()
    }

    /// Removes explicitly unblocked adjacent remote history sequences for `(host_id, thread_id)` (`I01`).
    pub fn remove_isolated_remote_history_seqs(
        &mut self,
        host_id: &str,
        thread_id: &str,
        seqs: &BTreeSet<i64>,
    ) {
        if seqs.is_empty() {
            return;
        }
        let key = (host_id.to_owned(), thread_id.to_owned());
        if let Some(set) = self.isolated_remote_history_seqs.get_mut(&key) {
            for seq in seqs {
                set.remove(seq);
            }
            if set.is_empty() {
                self.isolated_remote_history_seqs.remove(&key);
            }
        }
    }

    /// Clears all isolated remote history sequences for `(host_id, thread_id)` (`I01`).
    pub fn clear_isolated_remote_history_seqs(&mut self, host_id: &str, thread_id: &str) {
        self.isolated_remote_history_seqs
            .remove(&(host_id.to_owned(), thread_id.to_owned()));
    }

    pub fn note_abandoned_remote_in_flight(&mut self, host_id: String, thread_id: String) {
        const MAX_ABANDONED_REMOTE_IN_FLIGHT: usize = 16;
        let entry = self
            .abandoned_remote_in_flight_counts
            .entry((host_id, thread_id))
            .or_insert(0);
        *entry = entry.saturating_add(1).min(MAX_ABANDONED_REMOTE_IN_FLIGHT);
        self.prune_remote_aux_maps();
    }

    pub fn note_remote_duplicate_twin(&mut self, host_id: String, thread_id: String) {
        const MAX_REMOTE_DUPLICATE_TWINS: usize = 16;
        let entry = self
            .remote_duplicate_twin_counts
            .entry((host_id, thread_id))
            .or_insert(0);
        *entry = entry.saturating_add(1).min(MAX_REMOTE_DUPLICATE_TWINS);
        self.prune_remote_aux_maps();
    }

    pub fn remote_duplicate_twin_count(&self, host_id: &str, thread_id: &str) -> usize {
        self.remote_duplicate_twin_counts
            .iter()
            .find(|((h, t), _)| h == host_id && t == thread_id)
            .map(|(_, c)| *c)
            .unwrap_or(0)
    }

    pub fn consume_remote_duplicate_twin(&mut self, host_id: &str, thread_id: &str) -> bool {
        let key = (host_id.to_owned(), thread_id.to_owned());
        let Some(count) = self.remote_duplicate_twin_counts.get_mut(&key) else {
            return false;
        };
        if *count <= 1 {
            self.remote_duplicate_twin_counts.remove(&key);
        } else {
            *count -= 1;
        }
        true
    }

    pub fn clear_remote_duplicate_twins(&mut self, host_id: &str, thread_id: &str) {
        self.remote_duplicate_twin_counts
            .remove(&(host_id.to_owned(), thread_id.to_owned()));
    }

    pub fn clear_remote_disambiguation_for_req(&mut self, req: &ActivePageRequest) {
        self.remote_disambiguation_retried.remove(&req.generation);
        if let Some(ref h) = req.host_id {
            let key = (
                h.clone(),
                req.thread_id.clone(),
                req.direction,
                req.generation,
            );
            self.remote_disambiguation_keys.remove(&key);
            self.remote_disambiguating_pending_gens.remove(&key);
            self.clear_remote_slot_prefilled_seqs_for_req(req);
        }
    }

    pub fn is_remote_disambiguating_pending(&self, req: &ActivePageRequest) -> bool {
        req.host_id.as_ref().is_some_and(|h| {
            self.remote_disambiguating_pending_gens.contains(&(
                h.clone(),
                req.thread_id.clone(),
                req.direction,
                req.generation,
            ))
        })
    }

    /// Returns `true` strictly when `(host_id, thread_id, direction, generation)` is still in
    /// `remote_pending_dispatch_pages` awaiting disambiguation confirmation dispatch (`G01`).
    pub fn has_remote_disambiguating_pending(
        &self,
        host_id: &str,
        thread_id: &str,
        direction: PageDirection,
        generation: u64,
    ) -> bool {
        let key = (
            host_id.to_owned(),
            thread_id.to_owned(),
            direction,
            generation,
        );
        self.remote_disambiguating_pending_gens.contains(&key)
            && self.remote_pending_dispatch_pages.iter().any(|(r, _)| {
                r.host_id.as_deref() == Some(host_id)
                    && r.thread_id == thread_id
                    && r.direction == direction
                    && r.generation == generation
            })
    }

    /// Returns `true` strictly when a matching `(host_id, thread_id, direction, cursor_seq)` slot
    /// is still present in `remote_pending_dispatch_pages` (`G01`).
    pub fn has_remote_pending_slot(
        &self,
        host_id: &str,
        thread_id: &str,
        direction: PageDirection,
        cursor_seq: i64,
    ) -> bool {
        self.remote_pending_dispatch_pages.iter().any(|(req, _)| {
            req.host_id.as_deref() == Some(host_id)
                && req.thread_id == thread_id
                && req.direction == direction
                && req.cursor_seq == cursor_seq
        })
    }

    pub fn peek_remote_disambiguating_pending(
        &self,
        host_id: &str,
        thread_id: &str,
    ) -> Option<&(ActivePageRequest, Option<String>)> {
        self.remote_pending_dispatch_pages.iter().find(|(r, _)| {
            r.host_id.as_deref() == Some(host_id)
                && r.thread_id == thread_id
                && self.is_remote_disambiguating_pending(r)
        })
    }

    pub fn take_remote_disambiguating_pending(
        &mut self,
        host_id: &str,
        thread_id: &str,
        direction: Option<PageDirection>,
    ) -> Option<(ActivePageRequest, Option<String>)> {
        let pos = self
            .remote_pending_dispatch_pages
            .iter()
            .position(|(r, _)| {
                r.host_id.as_deref() == Some(host_id)
                    && r.thread_id == thread_id
                    && direction.is_none_or(|d| r.direction == d)
                    && self.is_remote_disambiguating_pending(r)
            })?;
        let (req, sw) = self.remote_pending_dispatch_pages.remove(pos)?;
        self.clear_remote_disambiguation_for_req(&req);
        Some((req, sw))
    }

    pub fn abandoned_remote_count(&self, host_id: &str, thread_id: &str) -> usize {
        self.abandoned_remote_in_flight_counts
            .iter()
            .find(|((h, t), _)| h == host_id && t == thread_id)
            .map(|(_, c)| *c)
            .unwrap_or(0)
    }

    pub fn consume_abandoned_remote_in_flight(&mut self, host_id: &str, thread_id: &str) -> bool {
        let key = (host_id.to_owned(), thread_id.to_owned());
        let Some(count) = self.abandoned_remote_in_flight_counts.get_mut(&key) else {
            return false;
        };
        if *count <= 1 {
            self.abandoned_remote_in_flight_counts.remove(&key);
        } else {
            *count -= 1;
        }
        true
    }

    pub fn has_active_remote_slot_for(&self, host_id: &str, thread_id: &str) -> bool {
        self.remote_in_flight_pages
            .iter()
            .any(|(r, _)| r.host_id.as_deref() == Some(host_id) && r.thread_id == thread_id)
            || self
                .remote_pending_dispatch_pages
                .iter()
                .any(|(r, _)| r.host_id.as_deref() == Some(host_id) && r.thread_id == thread_id)
    }

    pub fn peek_remote_in_flight(
        &self,
        host_id: &str,
        thread_id: &str,
    ) -> Option<&(ActivePageRequest, Option<String>)> {
        self.remote_in_flight_pages
            .iter()
            .find(|(r, _)| r.host_id.as_deref() == Some(host_id) && r.thread_id == thread_id)
    }

    pub fn take_next_remote_queued_for(
        &mut self,
        host_id: &str,
        thread_id: &str,
    ) -> Option<(ActivePageRequest, Option<String>)> {
        if self.has_active_remote_slot_for(host_id, thread_id) {
            return None;
        }
        let pos = self
            .remote_queued_pages
            .iter()
            .position(|(r, _)| r.host_id.as_deref() == Some(host_id) && r.thread_id == thread_id)?;
        self.remote_queued_pages.remove(pos)
    }

    /// Drains all remote page requests (`in_flight`, `pending_dispatch`, `queued`) except those
    /// matching `keep` (`C01`). When `record_abandoned` is `true`, every drained item that was
    /// already confirmed accepted by Core (`remote_in_flight_pages`) increments
    /// [`Self::abandoned_remote_in_flight_counts`].
    pub fn drain_remote_pages_except(
        &mut self,
        keep: Option<(&str, &str)>,
        record_abandoned: bool,
    ) -> Vec<(ActivePageRequest, Option<String>)> {
        let should_keep = |req: &ActivePageRequest| -> bool {
            keep.is_some_and(|(kh, kt)| req.host_id.as_deref() == Some(kh) && req.thread_id == kt)
        };
        let mut drained = Vec::new();

        let mut kept_in_flight = VecDeque::with_capacity(self.remote_in_flight_pages.len());
        let prev_in_flight = std::mem::take(&mut self.remote_in_flight_pages);
        for (req, sw) in prev_in_flight {
            if should_keep(&req) {
                kept_in_flight.push_back((req, sw));
            } else {
                self.clear_remote_disambiguation_for_req(&req);
                if let Some(ref h) = req.host_id {
                    self.clear_remote_duplicate_twins(h, &req.thread_id);
                    if record_abandoned {
                        self.note_abandoned_remote_in_flight(h.clone(), req.thread_id.clone());
                    }
                }
                drained.push((req, sw));
            }
        }
        self.remote_in_flight_pages = kept_in_flight;

        let mut kept_pending = VecDeque::with_capacity(self.remote_pending_dispatch_pages.len());
        let prev_pending = std::mem::take(&mut self.remote_pending_dispatch_pages);
        for (req, sw) in prev_pending {
            if should_keep(&req) {
                kept_pending.push_back((req, sw));
            } else {
                let was_disambig = self.is_remote_disambiguating_pending(&req);
                self.clear_remote_disambiguation_for_req(&req);
                if let Some(ref h) = req.host_id {
                    self.clear_remote_duplicate_twins(h, &req.thread_id);
                    if record_abandoned && was_disambig {
                        self.note_abandoned_remote_in_flight(h.clone(), req.thread_id.clone());
                    }
                }
                drained.push((req, sw));
            }
        }
        self.remote_pending_dispatch_pages = kept_pending;

        let mut kept_queued = VecDeque::with_capacity(self.remote_queued_pages.len());
        for (req, sw) in self.remote_queued_pages.drain(..) {
            if should_keep(&req) {
                kept_queued.push_back((req, sw));
            } else {
                drained.push((req, sw));
            }
        }
        self.remote_queued_pages = kept_queued;

        self.remote_duplicate_twin_counts
            .retain(|(h, t), _| keep.is_some_and(|(kh, kt)| h.as_str() == kh && t.as_str() == kt));
        self.isolated_remote_history_seqs
            .retain(|(h, t), _| keep.is_some_and(|(kh, kt)| h.as_str() == kh && t.as_str() == kt));
        self.remote_slot_prefilled_seqs
            .retain(|(h, t, _, _, _), _| {
                keep.is_some_and(|(kh, kt)| h.as_str() == kh && t.as_str() == kt)
            });

        drained
    }

    /// Drains all remote page requests belonging to any host in `hosts` (`C01`).
    pub fn drain_remote_pages_for_hosts(
        &mut self,
        hosts: &[String],
        record_abandoned: bool,
    ) -> Vec<(ActivePageRequest, Option<String>)> {
        if hosts.is_empty() {
            return Vec::new();
        }
        let matches_host = |req: &ActivePageRequest| -> bool {
            req.host_id
                .as_deref()
                .is_some_and(|h| hosts.iter().any(|target| target == h))
        };
        let mut drained = Vec::new();

        let mut kept_in_flight = VecDeque::with_capacity(self.remote_in_flight_pages.len());
        let prev_in_flight = std::mem::take(&mut self.remote_in_flight_pages);
        for (req, sw) in prev_in_flight {
            if matches_host(&req) {
                self.clear_remote_disambiguation_for_req(&req);
                if let Some(ref h) = req.host_id {
                    self.clear_remote_duplicate_twins(h, &req.thread_id);
                    if record_abandoned {
                        self.note_abandoned_remote_in_flight(h.clone(), req.thread_id.clone());
                    }
                }
                drained.push((req, sw));
            } else {
                kept_in_flight.push_back((req, sw));
            }
        }
        self.remote_in_flight_pages = kept_in_flight;

        let mut kept_pending = VecDeque::with_capacity(self.remote_pending_dispatch_pages.len());
        let prev_pending = std::mem::take(&mut self.remote_pending_dispatch_pages);
        for (req, sw) in prev_pending {
            if matches_host(&req) {
                let was_disambig = self.is_remote_disambiguating_pending(&req);
                self.clear_remote_disambiguation_for_req(&req);
                if let Some(ref h) = req.host_id {
                    self.clear_remote_duplicate_twins(h, &req.thread_id);
                    if record_abandoned && was_disambig {
                        self.note_abandoned_remote_in_flight(h.clone(), req.thread_id.clone());
                    }
                }
                drained.push((req, sw));
            } else {
                kept_pending.push_back((req, sw));
            }
        }
        self.remote_pending_dispatch_pages = kept_pending;

        let mut kept_queued = VecDeque::with_capacity(self.remote_queued_pages.len());
        for (req, sw) in self.remote_queued_pages.drain(..) {
            if matches_host(&req) {
                drained.push((req, sw));
            } else {
                kept_queued.push_back((req, sw));
            }
        }
        self.remote_queued_pages = kept_queued;

        self.remote_duplicate_twin_counts
            .retain(|(h, _), _| !hosts.iter().any(|target| target == h));
        self.isolated_remote_history_seqs
            .retain(|(h, _), _| !hosts.iter().any(|target| target == h));
        self.remote_slot_prefilled_seqs
            .retain(|(h, _, _, _, _), _| !hosts.iter().any(|target| target == h));

        drained
    }

    /// Drains all remote page requests for a specific `(host_id, thread_id)` (`C01`).
    pub fn drain_remote_pages_for_target(
        &mut self,
        host_id: &str,
        thread_id: &str,
        record_abandoned: bool,
    ) -> Vec<(ActivePageRequest, Option<String>)> {
        let matches_target = |req: &ActivePageRequest| -> bool {
            req.host_id.as_deref() == Some(host_id) && req.thread_id == thread_id
        };
        let mut drained = Vec::new();

        let mut kept_in_flight = VecDeque::with_capacity(self.remote_in_flight_pages.len());
        let prev_in_flight = std::mem::take(&mut self.remote_in_flight_pages);
        for (req, sw) in prev_in_flight {
            if matches_target(&req) {
                self.clear_remote_disambiguation_for_req(&req);
                if record_abandoned && let Some(ref h) = req.host_id {
                    self.note_abandoned_remote_in_flight(h.clone(), req.thread_id.clone());
                }
                drained.push((req, sw));
            } else {
                kept_in_flight.push_back((req, sw));
            }
        }
        self.remote_in_flight_pages = kept_in_flight;

        let mut kept_pending = VecDeque::with_capacity(self.remote_pending_dispatch_pages.len());
        let prev_pending = std::mem::take(&mut self.remote_pending_dispatch_pages);
        for (req, sw) in prev_pending {
            if matches_target(&req) {
                let was_disambig = self.is_remote_disambiguating_pending(&req);
                self.clear_remote_disambiguation_for_req(&req);
                if record_abandoned
                    && was_disambig
                    && let Some(ref h) = req.host_id
                {
                    self.note_abandoned_remote_in_flight(h.clone(), req.thread_id.clone());
                }
                drained.push((req, sw));
            } else {
                kept_pending.push_back((req, sw));
            }
        }
        self.remote_pending_dispatch_pages = kept_pending;

        let mut kept_queued = VecDeque::with_capacity(self.remote_queued_pages.len());
        for (req, sw) in self.remote_queued_pages.drain(..) {
            if matches_target(&req) {
                drained.push((req, sw));
            } else {
                kept_queued.push_back((req, sw));
            }
        }
        self.remote_queued_pages = kept_queued;
        self.clear_remote_duplicate_twins(host_id, thread_id);
        self.clear_isolated_remote_history_seqs(host_id, thread_id);
        self.remote_slot_prefilled_seqs
            .retain(|(h, t, _, _, _), _| !(h == host_id && t == thread_id));

        drained
    }

    fn advance_all_min_valid_generations(&mut self) {
        for consumer in [PageConsumer::Transcript, PageConsumer::LibraryInspector] {
            for direction in [PageDirection::Older, PageDirection::Newer] {
                let next = self.bump_generation(consumer, direction);
                self.set_min_valid_generation(consumer, direction, next);
            }
        }
    }

    fn drain_all_tracked_requests(&mut self) -> Vec<(ActivePageRequest, Option<String>)> {
        let mut drained = Vec::new();
        if let Some(req) = self.older_in_flight.take() {
            drained.push((req, None));
        }
        if let Some(req) = self.older_pending_dispatch.take() {
            drained.push((req, None));
        }
        if let Some(req) = self.newer_in_flight.take() {
            drained.push((req, None));
        }
        if let Some(req) = self.newer_pending_dispatch.take() {
            drained.push((req, None));
        }
        if let Some(req) = self.queued_older_transcript.take() {
            drained.push((req, None));
        }
        drained.extend(
            self.extra_queued_older_transcript
                .drain(..)
                .map(|req| (req, None)),
        );
        if let Some(req) = self.queued_older_inspector.take() {
            drained.push((req, None));
        }
        drained.extend(
            self.extra_queued_older_inspector
                .drain(..)
                .map(|req| (req, None)),
        );
        if let Some(req) = self.queued_newer_transcript.take() {
            drained.push((req, None));
        }
        drained.extend(
            self.extra_queued_newer_transcript
                .drain(..)
                .map(|req| (req, None)),
        );
        if let Some(req) = self.queued_newer_inspector.take() {
            drained.push((req, None));
        }
        drained.extend(
            self.extra_queued_newer_inspector
                .drain(..)
                .map(|req| (req, None)),
        );
        drained.extend(self.remote_in_flight_pages.drain(..));
        drained.extend(self.remote_pending_dispatch_pages.drain(..));
        drained.extend(self.remote_queued_pages.drain(..));
        self.remote_disambiguation_retried.clear();
        self.remote_disambiguation_keys.clear();
        self.remote_disambiguating_pending_gens.clear();
        self.remote_duplicate_twin_counts.clear();
        self.isolated_remote_history_seqs.clear();
        self.remote_slot_prefilled_seqs.clear();
        self.last_page_event_isolated = false;
        self.request_workspace_scopes.clear();
        self.invalidated_generations.clear();
        drained
    }

    /// Drains all in-flight, pending-dispatch, queued, and remote page requests, advances all
    /// `min_valid_gen` floors, and returns `(had_work_or_cleared_fence, drained_requests)` (`B02`).
    pub fn drain_all_with_error(
        &mut self,
        reason: impl Into<String>,
    ) -> (bool, Vec<(ActivePageRequest, Option<String>)>) {
        let had_work = self.has_pending_work();
        let was_fenced = self.lagged_fence_until_initial_snapshot;
        let had_fence_notice = self.fence_notice_active;
        let drained = self.drain_all_tracked_requests();
        self.abandoned_remote_in_flight_counts.clear();
        if had_work {
            self.advance_all_min_valid_generations();
        }
        self.lagged_fence_until_initial_snapshot = false;
        self.unconfirmed_live_channel_lag = false;
        self.deferred_until_active_reload_thread = None;
        self.fence_notice_active = false;
        let mut cleared_fence_notice = false;
        if had_work {
            self.last_error = Some(reason.into());
        } else if was_fenced && had_fence_notice {
            self.last_error = None;
            cleared_fence_notice = true;
        }
        (had_work || cleared_fence_notice, drained)
    }

    pub fn clear_all_with_error(&mut self, reason: impl Into<String>) -> bool {
        self.drain_all_with_error(reason).0
    }

    /// Fails and drains all pending/queued work on a non-disconnect recovery abort (such as
    /// timeout) while preserving [`Self::unconfirmed_live_channel_lag`] if no confirmed
    /// `InitialStateLoaded` was received on this live channel (`R2-04`, `B02`).
    pub fn drain_work_on_unconfirmed_abort(
        &mut self,
        reason: impl Into<String>,
    ) -> (bool, Vec<(ActivePageRequest, Option<String>)>) {
        let had_work = self.has_pending_work();
        let was_fenced = self.lagged_fence_until_initial_snapshot;
        let had_fence_notice = self.fence_notice_active;
        let mut abandoned_remotes: Vec<(String, String)> = self
            .remote_in_flight_pages
            .iter()
            .filter_map(|(r, _)| r.host_id.clone().map(|h| (h, r.thread_id.clone())))
            .collect();
        abandoned_remotes.extend(
            self.remote_pending_dispatch_pages
                .iter()
                .filter(|(r, _)| self.is_remote_disambiguating_pending(r))
                .filter_map(|(r, _)| r.host_id.clone().map(|h| (h, r.thread_id.clone()))),
        );
        let drained = self.drain_all_tracked_requests();
        for (h, t) in abandoned_remotes {
            self.note_abandoned_remote_in_flight(h, t);
        }
        if had_work {
            self.advance_all_min_valid_generations();
        }
        self.lagged_fence_until_initial_snapshot = false;
        if was_fenced {
            self.unconfirmed_live_channel_lag = true;
        }
        self.deferred_until_active_reload_thread = None;
        self.fence_notice_active = false;
        let mut cleared_fence_notice = false;
        if had_work {
            self.last_error = Some(reason.into());
        } else if was_fenced && had_fence_notice {
            self.last_error = None;
            cleared_fence_notice = true;
        }
        (had_work || cleared_fence_notice, drained)
    }

    pub fn clear_work_on_unconfirmed_abort(&mut self, reason: impl Into<String>) -> bool {
        self.drain_work_on_unconfirmed_abort(reason).0
    }

    pub fn has_any_request(&self) -> bool {
        self.transcript_older_generation > 0
            || self.transcript_newer_generation > 0
            || self.inspector_older_generation > 0
            || self.inspector_newer_generation > 0
    }

    /// Returns `true` if any active (in-flight, pending-dispatch, queued, extra-queued, or remote)
    /// page request matches `(consumer, host_id, thread_id, direction, cursor_seq)` (`B01`).
    pub fn is_page_active_for(
        &self,
        consumer: PageConsumer,
        host_id: Option<&str>,
        thread_id: &str,
        direction: PageDirection,
        cursor_seq: i64,
    ) -> bool {
        let matches = |req: &ActivePageRequest| {
            req.consumer == consumer
                && req.host_id.as_deref() == host_id
                && req.thread_id == thread_id
                && req.direction == direction
                && req.cursor_seq == cursor_seq
                && !self.invalidated_generations.contains(&(
                    req.consumer,
                    req.direction,
                    req.generation,
                ))
        };
        if host_id.is_some() {
            return self
                .remote_in_flight_pages
                .iter()
                .any(|(req, _)| matches(req))
                || self
                    .remote_pending_dispatch_pages
                    .iter()
                    .any(|(req, _)| matches(req))
                || self.remote_queued_pages.iter().any(|(req, _)| matches(req));
        }
        match direction {
            PageDirection::Older => {
                self.older_in_flight.as_ref().is_some_and(matches)
                    || self.older_pending_dispatch.as_ref().is_some_and(matches)
                    || match consumer {
                        PageConsumer::Transcript => {
                            self.queued_older_transcript.as_ref().is_some_and(matches)
                                || self.extra_queued_older_transcript.iter().any(matches)
                        }
                        PageConsumer::LibraryInspector => {
                            self.queued_older_inspector.as_ref().is_some_and(matches)
                                || self.extra_queued_older_inspector.iter().any(matches)
                        }
                    }
            }
            PageDirection::Newer => {
                self.newer_in_flight.as_ref().is_some_and(matches)
                    || self.newer_pending_dispatch.as_ref().is_some_and(matches)
                    || match consumer {
                        PageConsumer::Transcript => {
                            self.queued_newer_transcript.as_ref().is_some_and(matches)
                                || self.extra_queued_newer_transcript.iter().any(matches)
                        }
                        PageConsumer::LibraryInspector => {
                            self.queued_newer_inspector.as_ref().is_some_and(matches)
                                || self.extra_queued_newer_inspector.iter().any(matches)
                        }
                    }
            }
        }
    }

    /// Returns `true` when an identical `(consumer, host_id, thread_id, direction, cursor_seq,
    /// until_seq)` request is already active in flight, pending dispatch, or queued (`B01`).
    pub fn is_exact_page_active(
        &self,
        consumer: PageConsumer,
        host_id: Option<&str>,
        thread_id: &str,
        direction: PageDirection,
        cursor_seq: i64,
        until_seq: Option<i64>,
    ) -> bool {
        let matches = |req: &ActivePageRequest| {
            req.consumer == consumer
                && req.host_id.as_deref() == host_id
                && req.thread_id == thread_id
                && req.direction == direction
                && req.cursor_seq == cursor_seq
                && req.until_seq == until_seq
                && !self.invalidated_generations.contains(&(
                    req.consumer,
                    req.direction,
                    req.generation,
                ))
        };
        if host_id.is_some() {
            return self
                .remote_in_flight_pages
                .iter()
                .any(|(req, _)| matches(req))
                || self
                    .remote_pending_dispatch_pages
                    .iter()
                    .any(|(req, _)| matches(req))
                || self.remote_queued_pages.iter().any(|(req, _)| matches(req));
        }
        match direction {
            PageDirection::Older => {
                self.older_in_flight.as_ref().is_some_and(matches)
                    || self.older_pending_dispatch.as_ref().is_some_and(matches)
                    || match consumer {
                        PageConsumer::Transcript => {
                            self.queued_older_transcript.as_ref().is_some_and(matches)
                                || self.extra_queued_older_transcript.iter().any(matches)
                        }
                        PageConsumer::LibraryInspector => {
                            self.queued_older_inspector.as_ref().is_some_and(matches)
                                || self.extra_queued_older_inspector.iter().any(matches)
                        }
                    }
            }
            PageDirection::Newer => {
                self.newer_in_flight.as_ref().is_some_and(matches)
                    || self.newer_pending_dispatch.as_ref().is_some_and(matches)
                    || match consumer {
                        PageConsumer::Transcript => {
                            self.queued_newer_transcript.as_ref().is_some_and(matches)
                                || self.extra_queued_newer_transcript.iter().any(matches)
                        }
                        PageConsumer::LibraryInspector => {
                            self.queued_newer_inspector.as_ref().is_some_and(matches)
                                || self.extra_queued_newer_inspector.iter().any(matches)
                        }
                    }
            }
        }
    }

    /// Scope-aware variant of [`Self::is_exact_page_active`] ensuring local pagination requests
    /// never deduplicate across a migrated workspace/worktree root (`C02`).
    #[allow(clippy::too_many_arguments)]
    pub fn is_exact_page_active_in_scope(
        &self,
        consumer: PageConsumer,
        host_id: Option<&str>,
        thread_id: &str,
        direction: PageDirection,
        cursor_seq: i64,
        until_seq: Option<i64>,
        current_scope: Option<&str>,
    ) -> bool {
        if host_id.is_some() {
            return self.is_exact_page_active(
                consumer, host_id, thread_id, direction, cursor_seq, until_seq,
            );
        }
        let matches = |req: &ActivePageRequest| {
            req.consumer == consumer
                && req.host_id.is_none()
                && req.thread_id == thread_id
                && req.direction == direction
                && req.cursor_seq == cursor_seq
                && req.until_seq == until_seq
                && self.request_matches_scope(req, current_scope)
        };
        match direction {
            PageDirection::Older => {
                self.older_in_flight.as_ref().is_some_and(matches)
                    || self.older_pending_dispatch.as_ref().is_some_and(matches)
                    || match consumer {
                        PageConsumer::Transcript => {
                            self.queued_older_transcript.as_ref().is_some_and(matches)
                                || self.extra_queued_older_transcript.iter().any(matches)
                        }
                        PageConsumer::LibraryInspector => {
                            self.queued_older_inspector.as_ref().is_some_and(matches)
                                || self.extra_queued_older_inspector.iter().any(matches)
                        }
                    }
            }
            PageDirection::Newer => {
                self.newer_in_flight.as_ref().is_some_and(matches)
                    || self.newer_pending_dispatch.as_ref().is_some_and(matches)
                    || match consumer {
                        PageConsumer::Transcript => {
                            self.queued_newer_transcript.as_ref().is_some_and(matches)
                                || self.extra_queued_newer_transcript.iter().any(matches)
                        }
                        PageConsumer::LibraryInspector => {
                            self.queued_newer_inspector.as_ref().is_some_and(matches)
                                || self.extra_queued_newer_inspector.iter().any(matches)
                        }
                    }
            }
        }
    }

    /// Promotes a remote page request from `remote_pending_dispatch_pages` to `remote_in_flight_pages`.
    pub fn promote_remote_pending_to_in_flight(
        &mut self,
        host_id: &str,
        thread_id: &str,
        direction: PageDirection,
        cursor_seq: i64,
    ) -> bool {
        let pos = self
            .remote_pending_dispatch_pages
            .iter()
            .position(|(req, _)| {
                req.host_id.as_deref() == Some(host_id)
                    && req.thread_id == thread_id
                    && req.direction == direction
                    && req.cursor_seq == cursor_seq
            });
        if let Some(idx) = pos
            && let Some(entry) = self.remote_pending_dispatch_pages.remove(idx)
        {
            let disambig_key = (
                host_id.to_owned(),
                thread_id.to_owned(),
                direction,
                entry.0.generation,
            );
            if self
                .remote_disambiguating_pending_gens
                .remove(&disambig_key)
            {
                self.note_remote_duplicate_twin(host_id.to_owned(), thread_id.to_owned());
            }
            self.remote_in_flight_pages.push_back(entry);
            return true;
        }
        false
    }

    /// Removes a remote page request from `remote_pending_dispatch_pages` (e.g. exhaustion / disconnect).
    pub fn take_remote_pending(
        &mut self,
        host_id: &str,
        thread_id: &str,
        direction: PageDirection,
        cursor_seq: i64,
    ) -> Option<(ActivePageRequest, Option<String>)> {
        let pos = self
            .remote_pending_dispatch_pages
            .iter()
            .position(|(req, _)| {
                req.host_id.as_deref() == Some(host_id)
                    && req.thread_id == thread_id
                    && req.direction == direction
                    && req.cursor_seq == cursor_seq
            })?;
        let entry = self.remote_pending_dispatch_pages.remove(pos)?;
        let was_disambig = self.is_remote_disambiguating_pending(&entry.0);
        self.clear_remote_disambiguation_for_req(&entry.0);
        if was_disambig {
            self.note_abandoned_remote_in_flight(host_id.to_owned(), thread_id.to_owned());
        }
        Some(entry)
    }

    /// Pops the oldest matching in-flight remote page request for `(host_id, thread_id, direction)`.
    pub fn take_remote_in_flight(
        &mut self,
        host_id: &str,
        thread_id: &str,
        direction: PageDirection,
    ) -> Option<(ActivePageRequest, Option<String>)> {
        let pos = self.remote_in_flight_pages.iter().position(|(req, _)| {
            req.host_id.as_deref() == Some(host_id)
                && req.thread_id == thread_id
                && req.direction == direction
        })?;
        let (req, sw) = self.remote_in_flight_pages.remove(pos)?;
        self.clear_remote_slot_prefilled_seqs_for_req(&req);
        Some((req, sw))
    }

    /// Pops the oldest matching in-flight remote page request for `(host_id, thread_id)` regardless
    /// of direction (used for `CoreEvent::Error("LoadRemoteTranscriptPage(h/t)")`).
    pub fn take_remote_in_flight_any_dir(
        &mut self,
        host_id: &str,
        thread_id: &str,
    ) -> Option<(ActivePageRequest, Option<String>)> {
        let pos = self.remote_in_flight_pages.iter().position(|(req, _)| {
            req.host_id.as_deref() == Some(host_id) && req.thread_id == thread_id
        })?;
        let (req, sw) = self.remote_in_flight_pages.remove(pos)?;
        self.clear_remote_slot_prefilled_seqs_for_req(&req);
        Some((req, sw))
    }

    /// Enqueues `req` into the head slot or FIFO overflow queue without overwriting other threads'
    /// queued requests (`B01`). Returns `Some(replaced)` only when an existing queued request for
    /// the SAME `(host_id, thread_id)` with a DIFFERENT cursor/until_seq was replaced in place.
    pub fn push_queued_request(&mut self, req: ActivePageRequest) -> Option<ActivePageRequest> {
        let (head, extra) = match (req.direction, req.consumer) {
            (PageDirection::Older, PageConsumer::Transcript) => (
                &mut self.queued_older_transcript,
                &mut self.extra_queued_older_transcript,
            ),
            (PageDirection::Older, PageConsumer::LibraryInspector) => (
                &mut self.queued_older_inspector,
                &mut self.extra_queued_older_inspector,
            ),
            (PageDirection::Newer, PageConsumer::Transcript) => (
                &mut self.queued_newer_transcript,
                &mut self.extra_queued_newer_transcript,
            ),
            (PageDirection::Newer, PageConsumer::LibraryInspector) => (
                &mut self.queued_newer_inspector,
                &mut self.extra_queued_newer_inspector,
            ),
        };
        if let Some(existing) = head.as_mut() {
            if existing.host_id == req.host_id && existing.thread_id == req.thread_id {
                let prev = std::mem::replace(existing, req);
                return (prev.cursor_seq != existing.cursor_seq
                    || prev.until_seq != existing.until_seq)
                    .then_some(prev);
            }
        } else {
            *head = Some(req);
            return None;
        }
        if let Some(existing) = extra
            .iter_mut()
            .find(|e| e.host_id == req.host_id && e.thread_id == req.thread_id)
        {
            let prev = std::mem::replace(existing, req);
            return (prev.cursor_seq != existing.cursor_seq
                || prev.until_seq != existing.until_seq)
                .then_some(prev);
        }
        extra.push_back(req);
        None
    }

    pub fn current_generation(&self, consumer: PageConsumer, direction: PageDirection) -> u64 {
        match (consumer, direction) {
            (PageConsumer::Transcript, PageDirection::Older) => self.transcript_older_generation,
            (PageConsumer::Transcript, PageDirection::Newer) => self.transcript_newer_generation,
            (PageConsumer::LibraryInspector, PageDirection::Older) => {
                self.inspector_older_generation
            }
            (PageConsumer::LibraryInspector, PageDirection::Newer) => {
                self.inspector_newer_generation
            }
        }
    }

    pub fn bump_generation(&mut self, consumer: PageConsumer, direction: PageDirection) -> u64 {
        let slot = match (consumer, direction) {
            (PageConsumer::Transcript, PageDirection::Older) => {
                &mut self.transcript_older_generation
            }
            (PageConsumer::Transcript, PageDirection::Newer) => {
                &mut self.transcript_newer_generation
            }
            (PageConsumer::LibraryInspector, PageDirection::Older) => {
                &mut self.inspector_older_generation
            }
            (PageConsumer::LibraryInspector, PageDirection::Newer) => {
                &mut self.inspector_newer_generation
            }
        };
        *slot = slot.saturating_add(1);
        *slot
    }

    /// Invalidates `consumer` (advancing both `current_generation` and `min_valid_generation`
    /// floors) and returns all cancelled queued requests for terminal notification (`B01` / `B02`).
    pub fn drain_and_invalidate_consumer(
        &mut self,
        consumer: PageConsumer,
    ) -> Vec<ActivePageRequest> {
        let older_gen = self.bump_generation(consumer, PageDirection::Older);
        let newer_gen = self.bump_generation(consumer, PageDirection::Newer);
        self.set_min_valid_generation(consumer, PageDirection::Older, older_gen);
        self.set_min_valid_generation(consumer, PageDirection::Newer, newer_gen);
        let mut cancelled = Vec::new();
        match consumer {
            PageConsumer::Transcript => {
                if let Some(req) = self.queued_older_transcript.take() {
                    cancelled.push(req);
                }
                cancelled.extend(self.extra_queued_older_transcript.drain(..));
                if let Some(req) = self.queued_newer_transcript.take() {
                    cancelled.push(req);
                }
                cancelled.extend(self.extra_queued_newer_transcript.drain(..));
            }
            PageConsumer::LibraryInspector => {
                if let Some(req) = self.queued_older_inspector.take() {
                    cancelled.push(req);
                }
                cancelled.extend(self.extra_queued_older_inspector.drain(..));
                if let Some(req) = self.queued_newer_inspector.take() {
                    cancelled.push(req);
                }
                cancelled.extend(self.extra_queued_newer_inspector.drain(..));
            }
        }
        self.request_workspace_scopes
            .retain(|(c, _, _), _| *c != consumer);
        self.invalidated_generations
            .retain(|(c, _, _)| *c != consumer);
        cancelled
    }

    pub fn invalidate_consumer(&mut self, consumer: PageConsumer) {
        let _ = self.drain_and_invalidate_consumer(consumer);
    }

    pub fn take_next_queued(&mut self, direction: PageDirection) -> Option<ActivePageRequest> {
        match direction {
            PageDirection::Older => {
                // 1. Transcript queue (head + extra FIFO, skipping deferred thread if needed).
                loop {
                    let head_deferred = self
                        .queued_older_transcript
                        .as_ref()
                        .is_some_and(|req| self.is_transcript_deferred(&req.thread_id));
                    if head_deferred {
                        // Look for the first non-deferred valid entry in `extra_queued_older_transcript`.
                        let mut chosen = None;
                        let mut idx = 0usize;
                        while idx < self.extra_queued_older_transcript.len() {
                            let req = &self.extra_queued_older_transcript[idx];
                            if !self.is_generation_valid(
                                PageConsumer::Transcript,
                                PageDirection::Older,
                                req.generation,
                            ) {
                                if let Some(dropped) =
                                    self.extra_queued_older_transcript.remove(idx)
                                {
                                    self.remove_request_tracking(
                                        dropped.consumer,
                                        dropped.direction,
                                        dropped.generation,
                                    );
                                }
                                continue;
                            }
                            if !self.is_transcript_deferred(&req.thread_id) {
                                chosen = self.extra_queued_older_transcript.remove(idx);
                                break;
                            }
                            idx += 1;
                        }
                        if chosen.is_some() {
                            return chosen;
                        }
                        break;
                    }
                    let Some(req) = self.queued_older_transcript.take() else {
                        break;
                    };
                    self.queued_older_transcript = self.extra_queued_older_transcript.pop_front();
                    if self.is_generation_valid(
                        PageConsumer::Transcript,
                        PageDirection::Older,
                        req.generation,
                    ) {
                        return Some(req);
                    }
                    self.remove_request_tracking(req.consumer, req.direction, req.generation);
                }
                // 2. LibraryInspector queue (head + extra FIFO).
                while let Some(req) = self.queued_older_inspector.take() {
                    self.queued_older_inspector = self.extra_queued_older_inspector.pop_front();
                    if self.is_generation_valid(
                        PageConsumer::LibraryInspector,
                        PageDirection::Older,
                        req.generation,
                    ) {
                        return Some(req);
                    }
                    self.remove_request_tracking(req.consumer, req.direction, req.generation);
                }
                None
            }
            PageDirection::Newer => {
                // 1. Transcript queue (head + extra FIFO, skipping deferred thread if needed).
                loop {
                    let head_deferred = self
                        .queued_newer_transcript
                        .as_ref()
                        .is_some_and(|req| self.is_transcript_deferred(&req.thread_id));
                    if head_deferred {
                        let mut chosen = None;
                        let mut idx = 0usize;
                        while idx < self.extra_queued_newer_transcript.len() {
                            let req = &self.extra_queued_newer_transcript[idx];
                            if !self.is_generation_valid(
                                PageConsumer::Transcript,
                                PageDirection::Newer,
                                req.generation,
                            ) {
                                if let Some(dropped) =
                                    self.extra_queued_newer_transcript.remove(idx)
                                {
                                    self.remove_request_tracking(
                                        dropped.consumer,
                                        dropped.direction,
                                        dropped.generation,
                                    );
                                }
                                continue;
                            }
                            if !self.is_transcript_deferred(&req.thread_id) {
                                chosen = self.extra_queued_newer_transcript.remove(idx);
                                break;
                            }
                            idx += 1;
                        }
                        if chosen.is_some() {
                            return chosen;
                        }
                        break;
                    }
                    let Some(req) = self.queued_newer_transcript.take() else {
                        break;
                    };
                    self.queued_newer_transcript = self.extra_queued_newer_transcript.pop_front();
                    if self.is_generation_valid(
                        PageConsumer::Transcript,
                        PageDirection::Newer,
                        req.generation,
                    ) {
                        return Some(req);
                    }
                    self.remove_request_tracking(req.consumer, req.direction, req.generation);
                }
                // 2. LibraryInspector queue (head + extra FIFO).
                while let Some(req) = self.queued_newer_inspector.take() {
                    self.queued_newer_inspector = self.extra_queued_newer_inspector.pop_front();
                    if self.is_generation_valid(
                        PageConsumer::LibraryInspector,
                        PageDirection::Newer,
                        req.generation,
                    ) {
                        return Some(req);
                    }
                    self.remove_request_tracking(req.consumer, req.direction, req.generation);
                }
                None
            }
        }
    }
}

/// Maximum per-event thread transitions buffered before dropping oldest entries (`Prep-A`, `P2-15`).
pub const MAX_QUEUED_THREAD_TRANSITIONS: usize = 256;

/// Upper bound before an unresolved in-flight thread creation is treated as ambiguous and
/// releases its single-flight lock while keeping the user's draft intact (`R2-03`, `P2-09`).
pub const PENDING_THREAD_CREATE_TIMEOUT: Duration = Duration::from_secs(15);

/// Typed single-flight read tracking metadata carried on queued/backpressured search and
/// transcript pagination commands (`R2-04`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReadTrackMeta {
    Search {
        consumer: SearchConsumer,
        generation: u64,
    },
    Page {
        consumer: PageConsumer,
        direction: PageDirection,
        generation: u64,
    },
}

/// Origin of an in-flight first-message thread creation (`R2-03`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PendingCreateOrigin {
    Local,
    Remote,
}

/// Explicit 3-phase lifecycle of a single-flight thread creation (`R2-03`).
///
/// The 15 s [`PENDING_THREAD_CREATE_TIMEOUT`] ONLY begins once Core genuinely accepts the
/// command (`AcceptedAwaitingReply`). While still queued behind backpressure or a waiting-manual
/// write barrier (`QueuedUnaccepted`), it NEVER expires early so the write queue and pending
/// identity stay atomically consistent. Once timed out or rendered uncertain by `Lagged` recovery,
/// it transitions to `ExpiredAwaitingVerification` — retaining its identity and blocking
/// indistinguishable duplicate creates until reconciled or explicitly verified.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PendingCreateLifecycle {
    /// Queued in `pending_backpressure` or `exhausted_backpressure`, not yet accepted by Core.
    QueuedUnaccepted { command_id: u64 },
    /// Confirmed accepted by Core; bounded reply timeout starts at `accepted_at`.
    AcceptedAwaitingReply {
        command_id: u64,
        accepted_at: std::time::Instant,
    },
    /// Reply timed out or became ambiguous across recovery; slot remains occupied until
    /// reconciled by a late reply/snapshot/error or explicitly cleared via verification (`R2-03`).
    ExpiredAwaitingVerification {
        command_id: u64,
        accepted_at: std::time::Instant,
        expired_at: std::time::Instant,
        reason: String,
    },
}

/// Bounded cap on unresolved manually-released expired remote creates retained per
/// `(host_id, shared_workspace_id)` (`R2-03`).
pub const MAX_UNRESOLVED_EXPIRED_REMOTE_CREATES_PER_WORKSPACE: usize = 16;

/// Bounded cap on `(host_id, shared_workspace_id, thread_id)` triples remembered as already
/// consumed for expired-remote-create reconciliation/disambiguation (`R2-03`).
pub const MAX_RECONCILED_EXPIRED_REMOTE_IDS: usize = 256;

/// Bounded per-key upper cap on tracked remote open counts to prevent unbounded accumulation
/// when superseded remote streams are cancelled without emitting a terminal reply (`R2-03`).
pub const MAX_REMOTE_OPEN_COUNT_PER_KEY: usize = 1024;

/// Bounded global key cap on `accepted_remote_opens` to prevent unbounded growth in long
/// sessions when superseded streams are silently cancelled without terminal replies (`R2-03`).
pub const MAX_ACCEPTED_REMOTE_OPEN_KEYS: usize = 512;

/// Bounded global key cap on `evicted_remote_open_keys`, `opened_unclosed_streams`, and
/// `uncertain_opened_streams` (`R2-03`, R-205h R2).
pub const MAX_REMOTE_STREAM_AUX_KEYS: usize = 512;

/// Bounded deterministic FIFO deduplication ring of `(host_id, thread_id)` remote keys
/// (`R2-03`, R-205h R2). Evicts the oldest inserted entry when `max_len` is reached and supports
/// host-scoped purging.
#[derive(Debug, Clone, Default)]
pub struct BoundedRemoteKeyRing {
    order: VecDeque<(String, String)>,
    set: HashSet<(String, String)>,
}

impl BoundedRemoteKeyRing {
    pub fn contains(&self, key: &(String, String)) -> bool {
        self.set.contains(key)
    }

    pub fn len(&self) -> usize {
        self.set.len()
    }

    pub fn is_empty(&self) -> bool {
        self.set.is_empty()
    }

    pub fn insert(&mut self, key: (String, String), max_len: usize) {
        if self.set.contains(&key) {
            return;
        }
        while self.order.len() >= max_len {
            if let Some(oldest) = self.order.pop_front() {
                self.set.remove(&oldest);
            } else {
                break;
            }
        }
        self.set.insert(key.clone());
        self.order.push_back(key);
    }

    pub fn remove(&mut self, key: &(String, String)) -> bool {
        if self.set.remove(key) {
            self.order.retain(|k| k != key);
            true
        } else {
            false
        }
    }

    pub fn retain_hosts<F>(&mut self, mut keep_host: F)
    where
        F: FnMut(&str) -> bool,
    {
        self.set.retain(|(h, _)| keep_host(h));
        self.order.retain(|(h, _)| keep_host(h));
    }

    pub fn iter(&self) -> impl Iterator<Item = &(String, String)> {
        self.set.iter()
    }
}

/// Bounded deterministic FIFO deduplication ring of `(host_id, shared_workspace_id, thread_id)`
/// triples already consumed by expired-remote-create reconciliation/disambiguation (`R2-03`,
/// `R3 P2-2`). When capacity is reached, evicts the oldest inserted entry rather than an
/// arbitrary `HashSet` bucket.
#[derive(Debug, Clone, Default)]
pub struct ReconciledExpiredRemoteIdRing {
    order: VecDeque<(String, String, String)>,
    set: HashSet<(String, String, String)>,
}

impl ReconciledExpiredRemoteIdRing {
    pub fn contains(&self, key: &(String, String, String)) -> bool {
        self.set.contains(key)
    }

    pub fn len(&self) -> usize {
        self.set.len()
    }

    pub fn is_empty(&self) -> bool {
        self.set.is_empty()
    }

    pub fn insert(&mut self, key: (String, String, String), max_len: usize) {
        if self.set.contains(&key) {
            return;
        }
        while self.order.len() >= max_len {
            if let Some(oldest) = self.order.pop_front() {
                self.set.remove(&oldest);
            } else {
                break;
            }
        }
        self.set.insert(key.clone());
        self.order.push_back(key);
    }
}

/// One manually-released unresolved expired remote creation retained for bounded disambiguation
/// until reconciled by a late reply, error, authoritative snapshot, or explicit user open (`R2-03`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnresolvedExpiredRemoteCreate {
    pub preexisting_remote_thread_ids: HashSet<String>,
}

/// Registered identity for an in-flight local or remote thread creation (`R2-03`, `P2-08`, `P2-09`, `R2-P2-01`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PendingThreadCreate {
    pub origin: PendingCreateOrigin,
    pub lifecycle: PendingCreateLifecycle,
    pub selection_gen: u64,
    /// Selection target active immediately before this creation was submitted, enabling atomic
    /// rollback when transport is absent, immediately disconnected, or the queued create is
    /// cancelled (`R2-03`).
    pub prev_latest_selection: Option<LatestSelectionTarget>,
    pub host_id: Option<String>,
    pub shared_workspace_id: Option<String>,
    pub workspace_id: String,
    pub draft_key: String,
    /// Effective draft key placed in `SubmitOrigin::User` (may carry `QUEUED_SUBMIT_ORIGIN_PREFIX`).
    pub origin_draft_key: String,
    pub draft_version: u64,
    pub is_queued_submit: bool,
    pub created_at: std::time::Instant,
    /// Snapshot at creation time of thread IDs already known in `remote_host_states` for `host_id`
    /// plus any in-flight `OpenRemoteThread` targets on `host_id`. Excludes pre-existing/in-flight
    /// opens from hijacking creation without false-negatives if `RemoteHostThreadsLoaded` arrives
    /// before `RemoteThreadOpened` (`R2-P2-01`, `R2-P2-05`).
    pub preexisting_remote_thread_ids: HashSet<String>,
    /// True if `unresolved_expired_remote_creates[(host_id, shared_workspace_id)]` was non-empty
    /// when this remote creation was constructed (`R2-03`): once tainted at creation, ANY
    /// unassociated `RemoteThreadOpened` on `(host_id, shared_workspace_id)` is strictly forbidden
    /// from claiming this creation, wiping its draft, or switching active view/selection
    /// regardless of whether Y's reply or an earlier expired X's reply arrives first.
    pub tainted_at_creation: bool,
    /// Non-preexisting remote thread IDs observed on `(host_id, shared_workspace_id)` while this
    /// creation was `AcceptedAwaitingReply` and conservatively suppressed (`R2-03`): prevents a
    /// self-sustaining timeout loop when an expired `X` silently vanished or replies raced.
    pub observed_tainted_remote_ids: HashSet<String>,
}

impl PendingThreadCreate {
    pub fn command_id(&self) -> u64 {
        match &self.lifecycle {
            PendingCreateLifecycle::QueuedUnaccepted { command_id }
            | PendingCreateLifecycle::AcceptedAwaitingReply { command_id, .. }
            | PendingCreateLifecycle::ExpiredAwaitingVerification { command_id, .. } => *command_id,
        }
    }

    pub fn is_accepted(&self) -> bool {
        matches!(
            self.lifecycle,
            PendingCreateLifecycle::AcceptedAwaitingReply { .. }
        )
    }

    pub fn is_expired_awaiting_verification(&self) -> bool {
        matches!(
            self.lifecycle,
            PendingCreateLifecycle::ExpiredAwaitingVerification { .. }
        )
    }

    pub fn accepted_at(&self) -> Option<std::time::Instant> {
        match &self.lifecycle {
            PendingCreateLifecycle::QueuedUnaccepted { .. } => None,
            PendingCreateLifecycle::AcceptedAwaitingReply { accepted_at, .. }
            | PendingCreateLifecycle::ExpiredAwaitingVerification { accepted_at, .. } => {
                Some(*accepted_at)
            }
        }
    }

    pub fn expired_at(&self) -> Option<std::time::Instant> {
        match &self.lifecycle {
            PendingCreateLifecycle::ExpiredAwaitingVerification { expired_at, .. } => {
                Some(*expired_at)
            }
            PendingCreateLifecycle::QueuedUnaccepted { .. }
            | PendingCreateLifecycle::AcceptedAwaitingReply { .. } => None,
        }
    }

    /// Transitions this creation from `QueuedUnaccepted` to `AcceptedAwaitingReply` starting the
    /// bounded reply timeout clock at `accepted_at`.
    pub fn mark_accepted(&mut self, accepted_at: std::time::Instant) {
        if let PendingCreateLifecycle::QueuedUnaccepted { command_id } = &self.lifecycle {
            let command_id = *command_id;
            self.lifecycle = PendingCreateLifecycle::AcceptedAwaitingReply {
                command_id,
                accepted_at,
            };
        }
    }

    /// Transitions an `AcceptedAwaitingReply` creation into `ExpiredAwaitingVerification` without
    /// discarding its identity (`R2-03`). Returns `true` strictly on a real state transition.
    pub fn mark_expired_awaiting_verification(
        &mut self,
        expired_at: std::time::Instant,
        reason: String,
    ) -> bool {
        if let PendingCreateLifecycle::AcceptedAwaitingReply {
            command_id,
            accepted_at,
        } = &self.lifecycle
        {
            let command_id = *command_id;
            let accepted_at = *accepted_at;
            self.lifecycle = PendingCreateLifecycle::ExpiredAwaitingVerification {
                command_id,
                accepted_at,
                expired_at,
                reason,
            };
            true
        } else {
            false
        }
    }

    /// Returns `true` strictly when Core has accepted this creation AND the reply wait has
    /// exceeded [`PENDING_THREAD_CREATE_TIMEOUT`]. Unaccepted queued commands and already-expired
    /// verifications NEVER time out again.
    pub fn is_timed_out(&self, now: std::time::Instant) -> bool {
        match &self.lifecycle {
            PendingCreateLifecycle::QueuedUnaccepted { .. }
            | PendingCreateLifecycle::ExpiredAwaitingVerification { .. } => false,
            PendingCreateLifecycle::AcceptedAwaitingReply { accepted_at, .. } => {
                now.saturating_duration_since(*accepted_at) >= PENDING_THREAD_CREATE_TIMEOUT
            }
        }
    }
}

/// Snapshot of the latest non-ready preflight review produced by a real `UiIntent::SendDraft`
/// so `208` can correlate `PreflightRevalidateNotice` against exact `request_id` and draft
/// version without treating `Loading` as `Ready` (`Prep-B`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PendingPreflightReview {
    pub request_id: u64,
    pub draft_key: String,
    pub draft_version: u64,
    pub host_id: Option<String>,
    pub thread_id: Option<String>,
    pub annotations: Vec<DraftAnnotation>,
    pub outcome: PreflightReviewOutcome,
}

impl PendingPreflightReview {
    /// Returns `true` strictly when `notice` matches this pending snapshot's `request_id`,
    /// `draft_key`, and unchanged `draft_version` (`Prep-B`).
    pub fn matches_revalidate_notice(
        &self,
        notice: &PreflightRevalidateNotice,
        current_draft_version: u64,
    ) -> bool {
        self.request_id == notice.request_id
            && self.draft_key == notice.draft_key
            && self.draft_version == notice.draft_version
            && self.draft_version == current_draft_version
    }
}

/// Structured observable diagnostic report produced by every graceful exit run (`R2-01`).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ShutdownReport {
    /// Distinguishes offline/no-DB replay mode (`false`) from live `CoreRuntime` worker (`true`).
    pub had_core: bool,
    pub flushed_drafts: Vec<(String, u64)>,
    pub confirmed_drafts: Vec<(String, u64)>,
    pub rejected_drafts: Vec<String>,
    pub failed_drafts: Vec<String>,
    pub core_shutdown_invoked: bool,
    pub core_shutdown_completed: bool,
    pub core_shutdown_error: Option<String>,
    pub quit_emitted: bool,
}

impl ShutdownReport {
    pub fn has_failure(&self) -> bool {
        !self.rejected_drafts.is_empty()
            || !self.failed_drafts.is_empty()
            || self.core_shutdown_error.is_some()
    }

    pub fn diagnostic_summary(&self) -> Option<String> {
        if !self.has_failure() {
            return None;
        }
        let mut parts = Vec::new();
        if !self.rejected_drafts.is_empty() {
            parts.push(format!("拒收草稿: {}", self.rejected_drafts.join(", ")));
        }
        if !self.failed_drafts.is_empty() {
            parts.push(format!("未确认草稿: {}", self.failed_drafts.join(", ")));
        }
        if let Some(ref err) = self.core_shutdown_error {
            parts.push(format!("核心关停异常: {err}"));
        }
        Some(parts.join("；"))
    }
}

/// Latest user selection intent across local threads, remote threads, jump-to-seq, and explicit
/// new-thread empty state (local or remote; `F4`, `P2-3`, `R2-03`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LatestSelectionTarget {
    Thread {
        host_id: Option<String>,
        shared_workspace_id: Option<String>,
        thread_id: String,
        target_local_seq: Option<i64>,
        generation: u64,
    },
    /// User explicitly navigated to the blank local or remote new-thread composer (`UiIntent::NewThread`);
    /// late `ThreadSelected` / `ThreadTailPageLoaded` / unrelated `RemoteThreadOpened` replies
    /// must NOT steal focus back to an older session.
    NewThread {
        generation: u64,
        host_id: Option<String>,
        shared_workspace_id: Option<String>,
    },
}

impl LatestSelectionTarget {
    pub fn generation(&self) -> u64 {
        match self {
            Self::Thread { generation, .. } | Self::NewThread { generation, .. } => *generation,
        }
    }

    pub fn matches_local(&self, tid: &str) -> bool {
        matches!(
            self,
            Self::Thread {
                host_id: None,
                thread_id,
                ..
            } if thread_id == tid
        )
    }

    pub fn matches_local_with_seq(&self, tid: &str, expected_seq: Option<i64>) -> bool {
        matches!(
            self,
            Self::Thread {
                host_id: None,
                thread_id,
                target_local_seq,
                ..
            } if thread_id == tid && *target_local_seq == expected_seq
        )
    }

    pub fn matches_remote(&self, hid: &str, tid: &str) -> bool {
        matches!(
            self,
            Self::Thread {
                host_id: Some(host_id),
                thread_id,
                ..
            } if host_id == hid && thread_id == tid
        )
    }

    pub fn is_new_thread_with_gen(&self, expected_gen: u64) -> bool {
        matches!(self, Self::NewThread { generation, .. } if *generation == expected_gen)
    }
}

/// Async waiter woken when `CoreEvent::DraftSaved` confirms `(draft_key, target_version)` (`F3`).
#[derive(Debug, Clone)]
pub struct DraftSaveWaiter {
    pub draft_key: String,
    pub target_version: u64,
    pub tx: flume::Sender<bool>,
}

/// Display digest used to suppress redundant `monitor_rev` / `settings_rev` bumps on identical
/// memory telemetry samples (`F6`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MonitorDisplayDigest {
    pub tree_current_kib: Option<u64>,
    pub app_private_ws_kib: Option<u64>,
    pub summary_label: Option<String>,
    pub reclaim_running: bool,
    pub reclaim_alive_children: usize,
    pub reclaim_message: String,
}

/// Scoped local Codex new-thread permission staged strictly for one `(workspace_id, draft_key,
/// draft_generation)` and consumed at most once during local creation dispatch (`WO-209b`, `P0-01`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScopedNewCodexPermission {
    pub workspace_id: String,
    pub draft_key: String,
    pub draft_generation: u64,
    pub mode_id: String,
}

/// Authoritative parent-layer dispatch outcome for `UiIntent::SendDraft` (`WO-209b`, `P1-05`).
///
/// Explicitly separates reliable parent handoff (`Accepted`, `QueuedBackpressure`) from non-handoff
/// outcomes (`PendingPreflight`, `Rejected`) so `features/composer` never discards confirmed slash
/// commands, scoped config overrides, or queued items when the parent layer rejects or defers a send.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SubmitDispatchOutcome {
    Accepted,
    QueuedBackpressure,
    PendingPreflight,
    Rejected(String),
}

impl SubmitDispatchOutcome {
    /// Returns `true` strictly when parent-layer ownership has been transferred (`Accepted` or
    /// `QueuedBackpressure`).
    pub fn is_handed_off(&self) -> bool {
        matches!(self, Self::Accepted | Self::QueuedBackpressure)
    }
}

/// Monotonic receipt written at every exit of `bridge::dispatch::handle_submit_draft` (`WO-209b`, `P1-05`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SubmitDispatchReceipt {
    pub dispatch_seq: u64,
    pub outcome: SubmitDispatchOutcome,
}

/// Immutable preflight request identity context registered for live & queued submissions (`P1-01`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PreflightRequestContext {
    pub request_id: u64,
    pub draft_key: String,
    pub draft_version: u64,
    pub queue_item_id: Option<String>,
    pub annotations_fingerprint: String,
}

/// Computes the deterministic Diff-annotation fingerprint matching `features/workspace/diff_preflight.rs` (`P1-01`).
pub fn diff_annotations_fingerprint(annotations: &[DraftAnnotation]) -> String {
    let mut buf = String::new();
    for ann in annotations {
        if !is_diff_annotation(ann) {
            continue;
        }
        buf.push_str(&ann.id);
        buf.push('\u{1f}');
        buf.push_str(&ann.target_item_id);
        buf.push('\u{1f}');
        buf.push_str(&ann.source_start.to_string());
        buf.push(':');
        buf.push_str(&ann.source_end.to_string());
        buf.push('\u{1f}');
        buf.push_str(&ann.quote);
        buf.push('\u{1e}');
    }
    buf
}

/// Action category tracked in [`UiStore`] shared interaction submission locks (`C05`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SharedInteractionKind {
    Approval,
    Question,
}

/// Structured result of attributing an interaction `CoreEvent::Error` (`C04`, `C05`).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct InteractionErrorAttribution {
    pub unlocked: usize,
    pub ambiguous_ticket: Option<u64>,
    pub local_thread_ids: Vec<String>,
    pub remote_targets: Vec<(String, Option<String>, String)>,
}

/// Target-scoped permit for one Core-accepted `HydratePinnedThreads` reconcile read (`E04`).
///
/// Unrelated unsolicited `PinnedThreadsHydrated` frames (such as delegated child thread summaries)
/// whose thread IDs do not intersect `remaining_thread_ids` NEVER consume this permit.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SolicitedHydratePermit {
    pub ticket: u64,
    pub remaining_thread_ids: BTreeSet<String>,
}

/// Resolves the normalized authoritative workspace/worktree scope for a local `thread_id`,
/// matching `features/workspace/files_library.rs` (`C02`).
pub fn local_thread_workspace_scope(model: &WorkbenchStore, thread_id: &str) -> Option<String> {
    let raw = model
        .thread_worktree_for(thread_id)
        .map(|wt| wt.path.clone())
        .filter(|p| !p.trim().is_empty())
        .or_else(|| {
            model
                .threads
                .iter()
                .find(|t| t.id == thread_id)
                .or_else(|| {
                    model
                        .viewing_archived_thread
                        .as_ref()
                        .filter(|t| t.id == thread_id)
                })
                .and_then(|t| {
                    model
                        .workspaces
                        .iter()
                        .find(|w| w.id == t.workspace_id)
                        .map(|w| w.path.clone())
                        .filter(|p| !p.trim().is_empty())
                        .or_else(|| Some(t.workspace_id.clone()))
                })
        })?;
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let stripped = trimmed
        .strip_prefix(r"\\?\UNC\")
        .map(|rest| format!(r"\\{rest}"))
        .or_else(|| trimmed.strip_prefix(r"\\?\").map(str::to_owned))
        .unwrap_or_else(|| trimmed.to_owned());
    let mut norm = stripped.replace('\\', "/");
    while norm.len() > 1 && norm.ends_with('/') && !norm.ends_with(":/") {
        norm.pop();
    }
    if cfg!(windows) {
        norm = norm.to_ascii_lowercase();
    }
    (!norm.is_empty()).then_some(norm)
}

/// Unified interaction submission identity shared across `209` inline cards and `211` Pending (`P1-07`).
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct SharedInteractionKey {
    pub host_id: Option<String>,
    pub shared_workspace_id: Option<String>,
    pub thread_id: String,
    pub interaction_id: String,
}

/// Unified submission lock state for one [`SharedInteractionKey`] (`P1-07`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SharedSubmissionState {
    InFlight,
    Failed(String),
}

/// Authoritative parent-layer dispatch outcome for `UiIntent::ResolveApproval` (`P1-07`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ApprovalDispatchOutcome {
    Accepted,
    QueuedBackpressure,
    Disconnected,
    Rejected(String),
}

/// Monotonic receipt written by `bridge::dispatch` on `UiIntent::ResolveApproval` (`P1-07`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ApprovalDispatchReceipt {
    pub seq: u64,
    pub key: SharedInteractionKey,
    pub outcome: ApprovalDispatchOutcome,
}

/// Authoritative parent-layer dispatch outcome for `UiCommand::ImportLocalSessions` (`P1-13`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ImportDispatchOutcome {
    Accepted,
    QueuedBackpressure,
    Disconnected,
    Rejected(String),
}

/// Monotonic receipt written by `bridge::dispatch` on `UiCommand::ImportLocalSessions` (`P1-13`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImportDispatchReceipt {
    pub seq: u64,
    pub outcome: ImportDispatchOutcome,
}

/// Core-accepted local session import batch metadata used to prevent a late completion/error from
/// an earlier `OutcomeUncertain` batch `A` from settling or stealing focus from a newer active
/// batch `B` (`E07`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AcceptedImportBatch {
    pub seq: u64,
    pub item_count: usize,
    pub session_keys: BTreeSet<(HarnessKind, String)>,
    pub external_ids: BTreeSet<String>,
    pub marked_uncertain: bool,
}

/// Classification of an arriving `LocalSessionsImported` or `Error("ImportLocalSessions*")` event
/// against tracked accepted import batches (`E07`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ImportOutcomeAttribution {
    /// Matched the currently active (non-uncertain) import batch `seq`.
    ActiveBatch { seq: u64 },
    /// Matched an earlier `marked_uncertain` batch `seq` while a newer active batch is in flight.
    LateUncertainBatch { seq: u64 },
    /// Both an uncertain earlier batch and an active batch exist, and attribution is indeterminate.
    AmbiguousWithActiveBatch { uncertain_seq: u64, active_seq: u64 },
    /// No active batch in flight (or direct event without tracked batch).
    Unattributed,
}

/// Provenance of a protected remote interaction write awaiting authoritative confirmation (`I03`, `I04`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProtectedRemoteWriteOrigin {
    /// Accepted before `Lagged` / forward gap; its local RPC task has not yet emitted a
    /// terminal event, so removing it via snapshot reconciliation (`to_clear` or `to_fail`)
    /// must reserve 1 late-error absorption budget.
    PreLagUnobservedRpc,
    /// Promoted after `Lagged` and absorbed 1 ambiguous ID-less `ResolveRemoteInteraction`
    /// error (which may have belonged either to an earlier slow write `A` or to this write `Q`
    /// itself). Manual card refresh can unlock it cleanly without reserving new error budget.
    AbsorbedAmbiguousError,
}

/// All Stage 2 transient/domain event payloads preserved verbatim by `205` (`P1-8`, `F2`, `F4`)
/// so `206` / `208` / `211` / `213` / `215` never need to edit `bridge/reducer.rs`.
#[derive(Debug, Clone, Default)]
pub struct TransientPayloads {
    pub last_pairing_code: Option<IssuedPairingCode>,
    pub last_permissioned_pairing_code: Option<PermissionedPairingCodePayload>,
    pub last_cancelled_invite: Option<(String, bool)>,
    pub peer_grants: Vec<PeerPermissionGrant>,
    pub remote_workspace_dir: Option<RemoteWorkspaceDirSnapshot>,
    pub remote_workspace_file: Option<RemoteWorkspaceFileSnapshot>,
    pub thread_descendant_counts: BTreeMap<String, usize>,
    pub last_local_sessions_scan: Option<LocalSessionScanSummary>,
    pub last_local_sessions_import: Option<LocalSessionsImportSummary>,
    pub last_remote_delegations_reconciled: Option<RemoteDelegationsReconciledSnapshot>,
    pub next_prompts: Option<NextPromptsSnapshot>,
    pub prediction_tail_pending: BTreeMap<String, bool>,
    pub last_reference_excerpt: Option<ThreadReferenceExcerpt>,
    /// Isolated command-palette search results (`F4`: never pollutes `WorkbenchStore` sidebar results).
    pub palette_search_results: Option<ThreadSearchPage>,
    /// Monotonic sequence number incremented once per freshly landed Palette search page (`P1-14`).
    pub palette_search_result_seq: u64,
    /// `SearchCoordinatorState::palette_generation` that produced `palette_search_results` (`P1-14`).
    pub palette_search_result_generation: u64,
    /// Consumer-isolated Palette search error `(palette_generation, message)` (`P1-14`).
    pub palette_search_error: Option<(u64, String)>,
    /// Isolated sidebar search results snapshot (`P1-14`).
    pub sidebar_search_results: Option<ThreadSearchPage>,
    /// Monotonic sequence number incremented once per freshly landed Sidebar search page (`P1-14`).
    pub sidebar_search_result_seq: u64,
    /// `SearchCoordinatorState::sidebar_generation` that produced `sidebar_search_results` (`P1-14`).
    pub sidebar_search_result_generation: u64,
    /// Consumer-isolated Sidebar search error `(sidebar_generation, message)` (`P1-14`).
    pub sidebar_search_error: Option<(u64, String)>,
    /// Isolated Library Inspector transcript page (`F4`: never mutates active main transcript).
    pub library_inspector_page: Option<TranscriptPage>,
    /// Immutable preflight request contexts keyed by `request_id` (`P1-01`).
    pub preflight_request_contexts: HashMap<u64, PreflightRequestContext>,
    /// Shared interaction submission lock table unifying `209` cards and `211` Pending (`P1-07`).
    pub shared_interaction_submissions: HashMap<SharedInteractionKey, SharedSubmissionState>,
    /// Action kind (`Approval` vs `Question`) for each tracked [`SharedInteractionKey`] (`C05`).
    pub shared_interaction_kinds: HashMap<SharedInteractionKey, SharedInteractionKind>,
    /// Monotonic attempt counter assigning a unique token to every acquired interaction lock (`P1-1`).
    pub approval_attempt_seq: u64,
    /// Active attempt token for each `InFlight` [`SharedInteractionKey`] (`P1-1`).
    pub shared_interaction_attempt_tokens: HashMap<SharedInteractionKey, u64>,
    /// Strictly Core-accepted (`Ok(Queued | Coalesced)`) in-flight interaction attempts (`B03`, `C05`).
    /// Backpressured unaccepted commands remain in `queued_approval_attempts` only.
    pub accepted_interaction_attempts: HashMap<SharedInteractionKey, u64>,
    /// Monotonic ticket sequence stamping uncertain interactions & solicited reconcile reads (`C04`, `C06`).
    pub reconcile_ticket_seq: u64,
    /// Accepted interaction attempts whose outcome became ambiguous after a multi-candidate Core
    /// error or `SubscriberFrame::Lagged`, mapped to their `marked_ticket` watermark (`C04`, `C06`).
    pub uncertain_accepted_interactions: HashMap<SharedInteractionKey, u64>,
    /// Post-`Lagged` ticket waiting for confirmed `InitialStateLoaded` local reconciliation (`C06`).
    pub pending_lag_reconcile_ticket: Option<u64>,
    /// Post-`Lagged` ticket waiting for `AwaitingPinnedHydration` local reconciliation (`C06`).
    pub pending_lag_hydrate_reconcile_ticket: Option<u64>,
    /// Post-`Lagged` ticket waiting for `AwaitingActiveThreadReload` completion (`C06`).
    pub pending_lag_active_reload_ticket: Option<u64>,
    /// FIFO tickets of Core-accepted `HydratePinnedThreads` reconcile reads awaiting replies (`C04`).
    pub accepted_solicited_hydrate_tickets: VecDeque<u64>,
    /// FIFO tickets of backpressured (not yet accepted) solicited `HydratePinnedThreads` reads (`C04`).
    pub queued_solicited_hydrate_tickets: VecDeque<u64>,
    /// Target-scoped permits for Core-accepted `HydratePinnedThreads` reconcile reads (`E04`).
    pub accepted_solicited_hydrate_permits: VecDeque<SolicitedHydratePermit>,
    /// Target-scoped permits for backpressured (not yet accepted) `HydratePinnedThreads` reads (`E04`).
    pub queued_solicited_hydrate_permits: VecDeque<SolicitedHydratePermit>,
    /// Matched `(ticket, covered_thread_ids)` handed from `PumpDriver::recovery` to `reduce()`
    /// for the current `PinnedThreadsHydrated` frame (`E04`).
    pub current_frame_matched_hydrate_permit: Option<(u64, BTreeSet<String>)>,
    /// True when `PumpDriver` already classified the current `PinnedThreadsHydrated` frame via
    /// `RecoveryCoordinator`, preventing `reducer` from falling back to `UiStore`'s bare
    /// `consume_matching_solicited_hydrate_permit` (`M02`).
    pub current_frame_hydrate_classified_by_pump: bool,
    /// Queried local thread IDs confirmed absent/archived by the current solicited
    /// `PinnedThreadsHydrated` frame (empty reply or `threads.len() >= 2` partial reply, `M04`).
    pub current_frame_hydrate_confirmed_absent_ids: Vec<String>,
    /// Bounded follow-up query `(ticket, unseen_ids)` emitted when a multi-root solicited
    /// `HydratePinnedThreads` receives an ambiguous single-item reply (`threads.len() == 1`, `M04`).
    pub current_frame_hydrate_followup_ids: Option<(u64, Vec<String>)>,
    /// Pump-classified ownership for the current `Error("HydratePinnedThreads")` frame (`N11`):
    /// - `Some(Some(ticket))`: FIFO front was `Solicited(ticket)` — reclaim strictly `ticket`.
    /// - `Some(None)`: FIFO front was `Recovery` (or empty) — NEVER touch `UiStore` solicited tickets.
    /// - `None`: direct `reduce()` unit test without `PumpDriver` — retain legacy front-reclaim fallback.
    pub current_frame_hydrate_error_classified_by_pump: Option<Option<u64>>,
    /// True when the current `AwaitingPinnedHydration` frame only partially covered the expected
    /// recovery hydration set so `reducer` preserves `pending_initial_hydration` and borrows
    /// (without consuming) `pending_lag_hydrate_reconcile_ticket` (`G03`).
    pub current_frame_partial_recovery_hydrate: bool,
    /// Remaining expected recovery thread IDs confirmed absent/archived by the completing
    /// `AwaitingPinnedHydration` frame so their lingering local locks can be cleared (`G03`).
    pub current_frame_recovery_absent_ids: Vec<String>,
    /// True when `AwaitingPinnedHydration` reached the bounded partial refetch cap without
    /// proving remaining expected threads absent (`I02`: preserve unconfirmed caches/tabs/locks).
    pub current_frame_recovery_unconfirmed_exit: bool,
    /// Authoritative page-0 local thread IDs delivered by the most recent `InitialStateLoaded`
    /// snapshot (`G03`: separates page-0 covered tabs from off-page recovery targets and confirms
    /// truly absent threads during recovery hydration).
    pub last_initial_state_page0_local_ids: BTreeSet<String>,
    /// Core-accepted remote interaction keys protected from automatic reopen unlock, tagged with
    /// their exact provenance (`PreLagUnobservedRpc` vs `AbsorbedAmbiguousError`, `I03`, `I04`).
    pub protected_remote_writes: HashMap<SharedInteractionKey, ProtectedRemoteWriteOrigin>,
    /// Explicit reconcile tickets initiated by user-triggered manual card refresh (`G04`).
    pub manual_reconcile_tickets: HashSet<u64>,
    /// Per-`(host_id, thread_id)` FIFO queue of `(interaction_id, attempt_token)` pairs whose
    /// Core-accepted remote write was removed via snapshot reconciliation (`to_clear` or `to_fail`)
    /// before its local RPC task emitted a terminal event (`K03`, `K04`, `M05`, `M06`, bounded to
    /// 16 attempts per target; deduplicated strictly on identical `(id, non-zero token)` so same-ID
    /// retries keep independent network-responsibility entries).
    pub unobserved_remote_rpc_attempts: HashMap<(String, String), VecDeque<(String, u64)>>,
    /// Preserves active-view ownership across Core's `RemoteThreadClosed -> RemoteThreadOpened`
    /// reopen sequence when `latest_selection` is `None` and an accepted open is in flight (`J12`).
    pub reopening_active_remote_without_selection: Option<(String, String)>,
    /// Per-`(host_id, thread_id)` queue of `(skip_prior_opens, ticket)` for Core-accepted remote
    /// reconcile `OpenRemoteThread` reads, ensuring pre-existing in-flight opens never unlock newer
    /// uncertain interactions (`C06`).
    pub accepted_remote_reconcile_opens: HashMap<(String, String), VecDeque<(usize, u64)>>,
    /// Per-`(host_id, thread_id)` queue of backpressured (unaccepted) remote reconcile open tickets (`C06`).
    pub queued_remote_reconcile_opens: HashMap<(String, String), VecDeque<u64>>,
    /// Per-`(host_id, thread_id)` deferred reconcile ticket held when the user is viewing another
    /// session so background reconciliation NEVER closes the active remote view (`E05`).
    pub deferred_remote_reconcile_tickets: HashMap<(String, String), u64>,
    /// Per-`(host_id, thread_id)` single-flight FIFO queue serializing remote interaction writes
    /// so at most ONE `ResolveRemoteInteraction` is in flight per remote thread (`E06`).
    pub serialized_remote_interactions:
        HashMap<(String, String), VecDeque<(SharedInteractionKey, u64, UiCommand)>>,
    /// Count of Core-accepted remote interaction writes for `(host_id, thread_id)` whose network
    /// outcome has not yet returned (`E06`: blocks premature unlock while `> 0`).
    pub remote_unsettled_write_counts: HashMap<(String, String), usize>,
    /// Count of live-channel ambiguous `ResolveRemoteInteraction(H/T)` errors awaiting attribution
    /// against remaining accepted writes on `(host_id, thread_id)` (`E06`).
    pub remote_unattributed_error_counts: HashMap<(String, String), usize>,
    /// Authoritative `RemoteThreadOpened` pending snapshot deferred strictly while
    /// `remote_unsettled_write_counts[(host_id, thread_id)] > 0` (`E06`): once unsettled wire
    /// writes drop to `0`, ONLY keys confirmed still pending by this deferred snapshot with
    /// `snap_ticket >= marked_ticket` unlock to `Failed` (multi-candidate errors without a
    /// confirmed snapshot ALWAYS stay fail-closed!).
    pub deferred_wire_reconcile_snapshots:
        HashMap<(String, String), (Option<String>, Vec<PendingInteractionRef>, u64)>,
    /// Bounded (32-entry FIFO) pre-mutation workspace identity captured before
    /// `apply_remote_interaction_resolved` clears `pending_interactions` (`F09`).
    pub last_resolved_remote_interaction_workspaces:
        HashMap<(String, String, String), Option<String>>,
    /// Deterministic FIFO insertion order enforcing the 32-entry cap on
    /// [`Self::last_resolved_remote_interaction_workspaces`] (`F09`).
    pub last_resolved_remote_interaction_workspace_order: VecDeque<(String, String, String)>,
    /// Bounded (64-entry FIFO) cache of the latest authoritative `pending_interactions` carried by
    /// `CoreEvent::RemoteThreadOpened` per `(host_id, thread_id)` so background / off-focus remote
    /// reconciliation does not require `model.active_remote_thread` to hold focus (`C06`).
    pub last_authoritative_remote_pending:
        HashMap<(String, String), (Option<String>, Vec<PendingInteractionRef>)>,
    /// Deterministic FIFO insertion order enforcing the 64-entry cap on
    /// [`Self::last_authoritative_remote_pending`] (`C06`).
    pub last_authoritative_remote_pending_order: VecDeque<(String, String)>,
    /// Per-local-thread reconcile ticket armed when a `SelectThread` / `SelectThreadAtSeq` is
    /// accepted AFTER an interaction became uncertain (`C06`).
    pub accepted_local_select_reconcile_tickets: HashMap<String, u64>,
    /// Parallel FIFO tracking of `(key, attempt_seq)` for backpressured/exhausted interaction commands (`P1-1`, `C05`).
    pub queued_approval_attempts: VecDeque<(SharedInteractionKey, u64)>,
    /// Monotonic sequence counter for `UiIntent::ResolveApproval` dispatch receipts (`P1-07`).
    pub approval_dispatch_seq: u64,
    /// Latest authoritative approval dispatch receipt (`P1-07`).
    pub last_approval_dispatch_receipt: Option<ApprovalDispatchReceipt>,
    /// Monotonic sequence counter for `UiCommand::ImportLocalSessions` dispatch receipts (`P1-13`).
    pub import_dispatch_seq: u64,
    /// Latest authoritative import dispatch receipt (`P1-13`).
    pub last_import_dispatch_receipt: Option<ImportDispatchReceipt>,
    /// Parallel FIFO batch_seq list 1:1 with `ImportLocalSessions` in `pending_backpressure` (`P1-2`).
    pub pending_import_batches: VecDeque<u64>,
    /// Parallel FIFO batch_seq list 1:1 with `ImportLocalSessions` in `exhausted_backpressure` (`P1-2`).
    pub exhausted_import_batches: VecDeque<u64>,
    /// Batch sequence of an `ImportLocalSessions` command confirmed accepted by Core and awaiting
    /// `CoreEvent::LocalSessionsImported` or `CoreEvent::Error` (`B05`).
    pub accepted_in_flight_import_seq: Option<u64>,
    /// FIFO queue of Core-accepted import batches (retaining `marked_uncertain == true` batches
    /// until their late reply/error arrives so they never hijack a newer active batch `B`, `E07`).
    pub accepted_import_batches: VecDeque<AcceptedImportBatch>,
    /// FIFO queue of per-event classifications recorded by `bridge::reducer` for
    /// `LocalSessionsImported` events so same-batch multi-receipts never overwrite each other (`G05`).
    pub import_outcome_attributions: VecDeque<ImportOutcomeAttribution>,
    /// FIFO queue of per-event classifications recorded by `bridge::reducer` for
    /// `Error("ImportLocalSessions*")` events (`G05`).
    pub import_error_attributions: VecDeque<ImportOutcomeAttribution>,
    /// Unattributed terminal credits accumulated when an ambiguous import error or indeterminate
    /// outcome arrives while multiple accepted batches could still be running (`G07`).
    pub ambiguous_import_terminal_credits: usize,
    /// True when `SubscriberFrame::Lagged` occurred while `accepted_in_flight_import_seq` was set (`B05`).
    pub import_lagged_while_in_flight: bool,
    /// Uncertain-outcome notice `(batch_seq, reason)` emitted when an accepted import's reply may
    /// have been lost across `Lagged` or event-channel closure (`B05`).
    pub import_uncertain_outcome: Option<(u64, String)>,
    /// Terminal disconnect/backpressure-cancel failure for an in-flight import batch `(seq, reason)` (`P1-13`).
    pub import_terminal_failure: Option<(u64, String)>,
    /// Last typed draft mutation outcome (`F2`).
    pub last_draft_mutation: Option<DraftMutationResult>,
    /// Visible reason when preflight review or remote parameter validation blocked a send (`F2`).
    pub last_submit_rejection: Option<String>,
    /// Typed `(host_id, shared_workspace_id)` marker when `last_submit_rejection` holds a
    /// non-destructive remote-create verification reminder (`R2-03`, `R-205f R2 P2`).
    pub remote_create_verification_notice: Option<(String, String)>,
    /// Active non-ready preflight review snapshot bound to the real `SendDraft` `request_id` (`Prep-B`).
    pub pending_preflight_review: Option<PendingPreflightReview>,
    /// Latest thread run-state transition with `prev_running`, `prev_state` & `was_user_stop` (`F2`, `Prep-A`).
    pub last_thread_transition: Option<ThreadTransitionRecord>,
    /// Ordered per-event queue of all thread run-state transitions observed without overwriting
    /// earlier transitions in the same batch (`Prep-A`: drainable via `UiStore::drain_thread_transitions`).
    pub thread_transitions: Vec<ThreadTransitionRecord>,
    /// Explicit startup failure / initial-snapshot timeout / shutdown failure reason (`F4`, `R2-01`).
    pub startup_error: Option<String>,
    /// Scoped local Codex new-thread permission awaiting atomic single-use consumption on local
    /// creation dispatch (`WO-209b`, `P0-01`). Never read or sent for remote targets.
    pub staged_local_codex_permission: Option<ScopedNewCodexPermission>,
    /// Monotonic generation for local new-thread drafts (`WO-209b`, `P0-01`), incremented on every
    /// `NewThread`, `SelectThread`, `OpenRemoteThread`, `CloseRemoteThread`, or workspace switch
    /// while clearing `staged_local_codex_permission`.
    pub local_new_draft_generation: u64,
    /// Monotonic counter incremented at every exit of `handle_submit_draft` (`WO-209b`, `P1-05`).
    pub submit_dispatch_seq: u64,
    /// Latest authoritative submit dispatch receipt written by `handle_submit_draft` (`WO-209b`, `P1-05`).
    pub last_submit_dispatch_receipt: Option<SubmitDispatchReceipt>,
}

impl TransientPayloads {
    /// Records one `(interaction_id, attempt_token)` whose Core-accepted remote write was removed
    /// via snapshot reconciliation before its local RPC terminal event was observed (`K03`, `K04`,
    /// `M05`, `M06`). Deduplicates strictly when `attempt_token != 0` and the exact
    /// `(interaction_id, attempt_token)` is already queued; distinct retries of the same
    /// `interaction_id` always enqueue independent entries.
    pub(crate) fn record_unobserved_remote_rpc_attempt(
        &mut self,
        host_id: String,
        thread_id: String,
        interaction_id: String,
        attempt_token: u64,
    ) {
        const MAX_UNOBSERVED_REMOTE_RPC_ATTEMPTS: usize = 16;
        let queue = self
            .unobserved_remote_rpc_attempts
            .entry((host_id, thread_id))
            .or_default();
        if attempt_token != 0
            && queue.iter().any(|(existing_id, existing_tok)| {
                existing_id == &interaction_id && *existing_tok == attempt_token
            })
        {
            return;
        }
        while queue.len() >= MAX_UNOBSERVED_REMOTE_RPC_ATTEMPTS {
            let _ = queue.pop_front();
        }
        queue.push_back((interaction_id, attempt_token));
    }

    /// Enforces exact per-`(host_id, thread_id)` remote write counter conservation (`E06`):
    /// - When zero accepted remote interactions remain, clears `remote_unsettled_write_counts`,
    ///   `remote_unattributed_error_counts`, and `deferred_wire_reconcile_snapshots`.
    /// - Otherwise clamps `remote_unattributed_error_counts <= uncertain_accepted` (preventing
    ///   cross-round leakage onto newly submitted non-uncertain keys) and bounds
    ///   `remote_unsettled_write_counts <= remaining_accepted.saturating_sub(unattributed_errors)`
    ///   while preserving post-`Lagged` `0` state so `Lagged` recovery is never blocked.
    pub(crate) fn reconcile_remote_write_counters_for(&mut self, host_id: &str, thread_id: &str) {
        let rt_key = (host_id.to_owned(), thread_id.to_owned());
        let mut remaining_accepted = 0usize;
        let mut uncertain_accepted = 0usize;
        for key in self.accepted_interaction_attempts.keys() {
            if key.host_id.as_deref() == Some(host_id) && key.thread_id == thread_id {
                remaining_accepted += 1;
                if self.uncertain_accepted_interactions.contains_key(key) {
                    uncertain_accepted += 1;
                }
            }
        }
        if remaining_accepted == 0 {
            self.remote_unsettled_write_counts.remove(&rt_key);
            self.remote_unattributed_error_counts.remove(&rt_key);
            self.deferred_wire_reconcile_snapshots.remove(&rt_key);
            return;
        }
        let mut unattributed_errors = self
            .remote_unattributed_error_counts
            .get(&rt_key)
            .copied()
            .unwrap_or(0);
        if unattributed_errors > uncertain_accepted {
            unattributed_errors = uncertain_accepted;
            if unattributed_errors == 0 {
                self.remote_unattributed_error_counts.remove(&rt_key);
            } else {
                self.remote_unattributed_error_counts
                    .insert(rt_key.clone(), unattributed_errors);
            }
        }
        let max_in_flight = remaining_accepted.saturating_sub(unattributed_errors);
        if let Some(cur) = self.remote_unsettled_write_counts.get(&rt_key).copied() {
            let next_in_flight = cur.min(max_in_flight);
            if next_in_flight == 0 {
                self.remote_unsettled_write_counts.remove(&rt_key);
            } else {
                self.remote_unsettled_write_counts
                    .insert(rt_key, next_in_flight);
            }
        }
    }

    /// Applies a deferred authoritative `RemoteThreadOpened` snapshot stored while unsettled wire
    /// writes were still in flight (`E06`), unlocking ONLY matching same-workspace accepted keys
    /// confirmed still pending with `snap_ticket >= marked_ticket` once `in_flight_writes == 0`.
    pub(crate) fn apply_deferred_wire_reconcile_snapshot_if_settled(
        &mut self,
        host_id: &str,
        thread_id: &str,
        reason: &str,
    ) -> usize {
        let rt_key = (host_id.to_owned(), thread_id.to_owned());
        let in_flight = self
            .remote_unsettled_write_counts
            .get(&rt_key)
            .copied()
            .unwrap_or(0);
        if in_flight > 0 {
            return 0;
        }
        let Some((snap_sw, snap_pending, snap_ticket)) =
            self.deferred_wire_reconcile_snapshots.remove(&rt_key)
        else {
            return 0;
        };
        let remaining_accepted: Vec<SharedInteractionKey> = self
            .accepted_interaction_attempts
            .keys()
            .filter(|k| k.host_id.as_deref() == Some(host_id) && k.thread_id == thread_id)
            .cloned()
            .collect();
        if remaining_accepted.is_empty() {
            self.reconcile_remote_write_counters_for(host_id, thread_id);
            return 0;
        }
        let distinct_ws: BTreeSet<&str> = if snap_sw.is_none() {
            remaining_accepted
                .iter()
                .filter_map(|k| k.shared_workspace_id.as_deref())
                .collect()
        } else {
            BTreeSet::new()
        };
        let ambiguous_multi_ws = snap_sw.is_none() && distinct_ws.len() > 1;
        let to_fail: Vec<SharedInteractionKey> = remaining_accepted
            .into_iter()
            .filter(|k| {
                let sw_ok = match (snap_sw.as_deref(), k.shared_workspace_id.as_deref()) {
                    (Some(sw), Some(ksw)) => sw == ksw,
                    (None, Some(_)) if ambiguous_multi_ws => false,
                    _ => true,
                };
                let ticket_ok = self
                    .uncertain_accepted_interactions
                    .get(k)
                    .copied()
                    .is_some_and(|marked| snap_ticket >= marked);
                let still_pending = snap_pending.iter().any(|p| p.id == k.interaction_id);
                sw_ok && ticket_ok && still_pending
            })
            .collect();
        let mut unlocked = 0usize;
        for rem_key in to_fail {
            let remote_target = rem_key
                .host_id
                .clone()
                .map(|h| (h, rem_key.thread_id.clone()));
            let protected_origin = self.protected_remote_writes.remove(&rem_key);
            let was_accepted_remote = self
                .accepted_interaction_attempts
                .remove(&rem_key)
                .is_some()
                && rem_key.host_id.is_some();
            let attempt_token = self
                .shared_interaction_attempt_tokens
                .remove(&rem_key)
                .unwrap_or(0);
            self.uncertain_accepted_interactions.remove(&rem_key);
            self.shared_interaction_kinds.remove(&rem_key);
            if matches!(
                self.shared_interaction_submissions.get(&rem_key),
                Some(SharedSubmissionState::InFlight)
            ) {
                let key_id = rem_key.interaction_id.clone();
                self.shared_interaction_submissions
                    .insert(rem_key, SharedSubmissionState::Failed(reason.to_owned()));
                if was_accepted_remote
                    && protected_origin.is_some()
                    && let Some((h, t)) = remote_target
                {
                    self.record_unobserved_remote_rpc_attempt(h, t, key_id, attempt_token);
                }
                unlocked += 1;
            }
        }
        if unlocked > 0 {
            if let Some(cnt) = self.remote_unattributed_error_counts.get_mut(&rt_key) {
                *cnt = cnt.saturating_sub(unlocked);
                if *cnt == 0 {
                    self.remote_unattributed_error_counts.remove(&rt_key);
                }
            }
            self.reconcile_remote_write_counters_for(host_id, thread_id);
        }
        unlocked
    }

    /// Reconciles remaining `marked_uncertain` import batches against accumulated
    /// `ambiguous_import_terminal_credits` (`G07`): once `uncertain_left <= credits`, every
    /// remaining uncertain batch has been accounted for by prior ambiguous terminal events.
    pub(crate) fn reconcile_uncertain_import_credits(&mut self) {
        let uncertain_left = self
            .accepted_import_batches
            .iter()
            .filter(|b| b.marked_uncertain)
            .count();
        if uncertain_left == 0 {
            self.ambiguous_import_terminal_credits = 0;
        } else if uncertain_left <= self.ambiguous_import_terminal_credits {
            self.accepted_import_batches.retain(|b| !b.marked_uncertain);
            self.ambiguous_import_terminal_credits = 0;
        }
    }

    /// Appends one per-event `LocalSessionsImported` attribution into the bounded FIFO queue (`G05`).
    pub(crate) fn push_import_outcome_attribution(&mut self, attr: ImportOutcomeAttribution) {
        const MAX_ATTRIBUTION_QUEUE: usize = 64;
        while self.import_outcome_attributions.len() >= MAX_ATTRIBUTION_QUEUE {
            let _ = self.import_outcome_attributions.pop_front();
        }
        self.import_outcome_attributions.push_back(attr);
    }

    /// Appends one per-event `Error("ImportLocalSessions*")` attribution into the bounded FIFO queue (`G05`).
    pub(crate) fn push_import_error_attribution(&mut self, attr: ImportOutcomeAttribution) {
        const MAX_ATTRIBUTION_QUEUE: usize = 64;
        while self.import_error_attributions.len() >= MAX_ATTRIBUTION_QUEUE {
            let _ = self.import_error_attributions.pop_front();
        }
        self.import_error_attributions.push_back(attr);
    }
}

/// Queued command retained after [`workbench_core::command::CommandSendError::Backpressure`].
#[derive(Debug, Clone)]
pub struct BackpressuredCommand {
    pub command: UiCommand,
    pub idempotent: bool,
    pub attempts: u8,
    /// True when a mutating head command hit auto-retry cap and now blocks all later writes (`R2-02`).
    pub waiting_manual: bool,
    /// Preserved recovery generation/phase/target metadata until Core accepts the command (`R2-05`).
    pub recovery: Option<RecoveryCommandMeta>,
    /// Preserved single-flight read ownership metadata until Core accepts or drops the command (`R2-04`).
    pub read_track: Option<ReadTrackMeta>,
    /// Associated unaccepted creation command ID for atomic cancellation/cleanup (`R2-03`).
    pub pending_create_id: Option<u64>,
}

impl BackpressuredCommand {
    pub fn new(command: UiCommand, idempotent: bool) -> Self {
        Self {
            command,
            idempotent,
            attempts: 0,
            waiting_manual: false,
            recovery: None,
            read_track: None,
            pending_create_id: None,
        }
    }
}

/// Overlay / modal / menu visibility flags consolidated in one place so `ShellShortcutGuard`,
/// `EscStackState`, and `BlockingModalState` stay strictly consistent (`F7`).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct OverlayFlags {
    pub is_composing: bool,
    pub palette_open: bool,
    pub palette_initial_query: Option<String>,
    pub mention_menu_open: bool,
    pub slash_menu_open: bool,
    pub header_more_menu_open: bool,
    pub workspace_quick_menu_open: bool,
    pub new_thread_menu_open: bool,
    pub add_workspace_menu_open: bool,
    pub workspace_context_menu_open: bool,
    pub thread_context_menu_open: bool,
    pub composer_menu_open: bool,
    pub dangerous_confirm_open: bool,
    pub slash_template_modal_open: bool,
    pub peer_manager_open: bool,
    pub annotation_popover_open: bool,
    pub rename_modal_open: bool,
    pub archive_confirm_open: bool,
    pub runtime_monitor_open: bool,
    pub import_sessions_open: bool,
    pub editing_user_message: bool,
    pub diff_editor_open: bool,
    pub scratchpad_conflict_open: bool,
    pub lightbox_open: bool,
    pub composer_focused: bool,
    pub has_clearable_selection: bool,
}

impl OverlayFlags {
    pub fn to_shortcut_guard(&self) -> ShellShortcutGuard {
        ShellShortcutGuard {
            is_composing: self.is_composing,
            slash_template_modal_open: self.slash_template_modal_open,
            peer_manager_open: self.peer_manager_open,
            dangerous_confirm_open: self.dangerous_confirm_open,
            palette_open: self.palette_open,
            annotation_popover_open: self.annotation_popover_open,
            rename_modal_open: self.rename_modal_open,
            archive_confirm_open: self.archive_confirm_open,
            runtime_monitor_open: self.runtime_monitor_open,
            import_sessions_open: self.import_sessions_open,
            editing_user_message: self.editing_user_message,
            diff_editor_open: self.diff_editor_open,
            scratchpad_conflict_open: self.scratchpad_conflict_open,
            lightbox_open: self.lightbox_open,
        }
    }

    pub fn to_blocking_modal_state(&self) -> BlockingModalState {
        BlockingModalState {
            palette_open: self.palette_open,
            runtime_monitor_open: self.runtime_monitor_open,
            import_sessions_open: self.import_sessions_open,
            peer_manager_open: self.peer_manager_open,
            slash_template_modal_open: self.slash_template_modal_open,
            rename_modal_open: self.rename_modal_open,
            archive_confirm_open: self.archive_confirm_open,
            dangerous_confirm_open: self.dangerous_confirm_open,
            scratchpad_conflict_open: self.scratchpad_conflict_open,
            annotation_popover_open: self.annotation_popover_open,
            lightbox_open: self.lightbox_open,
        }
    }

    pub fn to_esc_stack_state(&self, drawer_open: bool, toast_visible: bool) -> EscStackState {
        EscStackState {
            is_composing: self.is_composing,
            lightbox_open: self.lightbox_open,
            scratchpad_conflict_open: self.scratchpad_conflict_open,
            import_sessions_open: self.import_sessions_open,
            palette_open: self.palette_open,
            mention_menu_open: self.mention_menu_open,
            slash_menu_open: self.slash_menu_open,
            header_more_menu_open: self.header_more_menu_open,
            workspace_quick_menu_open: self.workspace_quick_menu_open,
            new_thread_menu_open: self.new_thread_menu_open,
            add_workspace_menu_open: self.add_workspace_menu_open,
            workspace_context_menu_open: self.workspace_context_menu_open,
            thread_context_menu_open: self.thread_context_menu_open,
            composer_menu_open: self.composer_menu_open,
            dangerous_confirm_open: self.dangerous_confirm_open,
            slash_template_modal_open: self.slash_template_modal_open,
            peer_manager_open: self.peer_manager_open,
            annotation_popover_open: self.annotation_popover_open,
            drawer_open,
            narrow_sidebar_drawer_open: false,
            toast_visible,
            has_clearable_selection: self.has_clearable_selection,
        }
    }
}

/// Buffered user recovery target queued while `PumpDriver` was momentarily borrowed (`R2-05`, `R2-06`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PendingRecoveryTarget {
    pub local_thread: Option<String>,
    pub target_local_seq: Option<i64>,
    pub remote_thread: Option<(String, String, Option<String>)>,
}

/// Type alias for the recovery target update hook invoked when the user switches threads mid-recovery.
pub type RecoveryTargetHook =
    Rc<dyn Fn(Option<String>, Option<i64>, Option<(String, String, Option<String>)>)>;

/// Root NSH reactive store shared across `workbench` and `settings` windows.
pub struct UiStore {
    pub app_owner: Owner,
    pub model: RefCell<WorkbenchStore>,
    pub signals: DomainSignals,
    pub rows: RefCell<RowStore>,
    pub core: Option<Arc<CoreHandle>>,
    pub preferences: Signal<UiPreferences>,
    pub toast: RefCell<ToastController>,
    pub focus_rings: RefCell<FocusRingRegistry>,
    pub metrics: RefCell<PumpMetrics>,
    pub layout: RefCell<LayoutState>,
    pub chrome_mode: WindowChromeMode,
    pub initial_tab: RightPanelTab,
    pub overlays: RefCell<OverlayFlags>,
    pub session_tabs: RefCell<SessionTabsState>,
    pub settings_coordinator: RefCell<SettingsOpenCoordinator>,
    pub settings_window_ref: RefCell<Option<WindowRef>>,
    pub pending_backpressure: RefCell<Vec<BackpressuredCommand>>,
    /// Commands whose automatic retries exhausted: preserved verbatim for manual retry or cancel (`F3`).
    pub exhausted_backpressure: RefCell<Vec<BackpressuredCommand>>,
    pub codex_rate_limits: RefCell<Option<CodexRateLimitsSnapshot>>,
    pub watchdog_alerts: RefCell<Vec<WatchdogAlertEntry>>,
    pub btw_streams: RefCell<BTreeMap<String, BtwStreamState>>,
    pub transient: RefCell<TransientPayloads>,
    pub needs_page_reload: RefCell<BTreeSet<(Origin, String)>>,
    /// Draft keys modified locally and not yet confirmed persisted by `CoreEvent::DraftSaved` (`F2`/`F3`).
    pub dirty_draft_owners: RefCell<BTreeMap<String, u64>>,
    /// Highest `(version, applied)` confirmed by `CoreEvent::DraftSaved` per `draft_key` (`F2`/`F3`).
    pub confirmed_draft_versions: RefCell<BTreeMap<String, (u64, bool)>>,
    /// Active exit waiters awaiting matching `CoreEvent::DraftSaved` receipts (`F3`).
    pub draft_save_waiters: RefCell<Vec<DraftSaveWaiter>>,
    /// Ownership of the latest in-flight search request (`F4`, mirrored from `search_coordinator`).
    pub active_search: RefCell<Option<ActiveSearchRequest>>,
    /// Consumer-isolated single-flight search coordinator (`R2-04`).
    pub search_coordinator: RefCell<SearchCoordinatorState>,
    /// Ownership of the latest in-flight transcript page request (`F4`, mirrored from `page_coordinator`).
    pub active_page_request: RefCell<Option<ActivePageRequest>>,
    /// Consumer-isolated single-flight history page coordinator (`R2-04`).
    pub page_coordinator: RefCell<PageCoordinatorState>,
    /// Latest user thread selection intent (`F4`, `R2-03`).
    pub latest_selection: RefCell<Option<LatestSelectionTarget>>,
    /// Registered in-flight local/remote thread creation identity (`R2-03`).
    pub pending_thread_create: RefCell<Option<PendingThreadCreate>>,
    /// Bounded per-`(host_id, shared_workspace_id)` queue of manually-released unresolved expired
    /// remote creates (`R2-03`, `R3-1`): while non-empty, unassociated `RemoteThreadOpened` events
    /// are disambiguated as background summaries under strict arrival conservation (never stealing
    /// a newer create `Y`/`Z` or wiping drafts), and entries exit only via conservation-preserving
    /// replies (`m >= 2` while a tainted create is active, or `m >= 1` when no active create owns
    /// `(H, W)`), `CoreEvent::Error`, or explicit user acknowledgement
    /// (`acknowledge_unresolved_remote_creates`). List snapshots/pagination (`InitialStateLoaded` /
    /// `RemoteHostThreadsLoaded`) NEVER auto-pop entries!
    pub unresolved_expired_remote_creates:
        RefCell<BTreeMap<(String, String), VecDeque<UnresolvedExpiredRemoteCreate>>>,
    /// Bounded deterministic FIFO deduplication ring of `(host_id, shared_workspace_id, thread_id)`
    /// triples already consumed by expired-remote-create reconciliation/disambiguation (`R2-03`,
    /// `R3 P2-2`), preventing a thread consumed for an earlier expired `X1` from falsely popping a
    /// second queued `X2` on subsequent snapshots or replies.
    pub reconciled_expired_remote_ids: RefCell<ReconciledExpiredRemoteIdRing>,
    /// Derived key set of `(host_id, thread_id)` remote opens with at least one pending effect,
    /// backpressured command, or Core-accepted in-flight `OpenRemoteThread` (`R2-03`, `R2-P2-01`).
    pub in_flight_remote_opens: RefCell<HashSet<(String, String)>>,
    /// Exact count of `OpenRemoteThread(host_id, thread_id)` calls confirmed accepted by Core
    /// (`Queued | Coalesced` or backpressure retry success) and not yet consumed by
    /// `RemoteThreadOpened` or pre-open `CoreEvent::Error("OpenRemoteThread" | "RemoteThreadStream")`
    /// (`R2-03`, `P2-1`).
    pub accepted_remote_opens: RefCell<HashMap<(String, String), usize>>,
    /// Deterministic FIFO insertion order for keys in [`Self::accepted_remote_opens`] so global
    /// key capping (`MAX_ACCEPTED_REMOTE_OPEN_KEYS`) evicts the oldest unprotected key (`R2-03`).
    accepted_remote_open_order: RefCell<VecDeque<(String, String)>>,
    /// Bounded conservative FIFO ring of `(host_id, thread_id)` keys evicted from
    /// [`Self::accepted_remote_opens`] (`R2-03`, R-205h R2): late `RemoteThreadOpened` replies
    /// for keys in this ring are still treated as `from_known_open` and included in
    /// `preexisting_remote_thread_ids` so eviction never drops provenance protection.
    pub evicted_remote_open_keys: RefCell<BoundedRemoteKeyRing>,
    /// Count of remote streams that have already emitted `RemoteThreadOpened` without a matching
    /// `RemoteThreadClosed` or post-open `RemoteThreadStream` error, preventing post-open stream
    /// errors on an older stream from consuming a newer accepted open token (`R2-03`, R-205h P1).
    pub opened_unclosed_streams: RefCell<HashMap<(String, String), usize>>,
    /// Deterministic FIFO insertion order for keys in [`Self::opened_unclosed_streams`] to bound
    /// long-session memory growth (`R2-03`, R-205h R2).
    opened_unclosed_stream_order: RefCell<VecDeque<(String, String)>>,
    /// Bounded ring of `(host_id, thread_id)` streams whose `RemoteThreadOpened` was dropped by
    /// recovery (`DropStale` / `DropAmbiguousAndRefetch`) or evicted from `opened_unclosed_streams`,
    /// preventing subsequent `RemoteThreadStream` errors from consuming an accepted open token
    /// (`R2-03`, R-205h R2).
    pub uncertain_opened_streams: RefCell<BoundedRemoteKeyRing>,
    /// Set on `SubscriberFrame::Lagged` when an `Opened` frame may have been lost in transit;
    /// conservatively prevents `Error("RemoteThreadStream")` from consuming `accepted_remote_opens`
    /// until all tracked remote opens, opened streams, and pending/unresolved remote creates clear
    /// (`R2-03`, R-205h R2).
    pub remote_stream_mirror_uncertain: Cell<bool>,
    /// Exact count of `OpenRemoteThread(host_id, thread_id)` commands currently queued in
    /// `pending_backpressure` awaiting Core channel capacity (`R2-03`, `P2-1`).
    pub backpressured_remote_opens: RefCell<HashMap<(String, String), usize>>,
    /// Exact count of `OpenRemoteThread(host_id, thread_id)` commands emitted as reducer effects
    /// (`EffectRequest::DispatchCommand`) prior to entering `dispatch_core_command_with_tracking`
    /// (`R2-03`).
    pub pending_effect_remote_opens: RefCell<HashMap<(String, String), usize>>,
    /// True once an authoritative paired-peer list/snapshot (`InitialStateLoaded`,
    /// `PairedPeersLoaded`, `PairedPeerRevocationUpdated`, `PairedPeerRemoved`, `PeerPaired`) has
    /// been applied, distinguishing startup unknown peers from an authoritative empty list (`R2-06`).
    pub paired_peers_authoritative: Cell<bool>,
    /// Pending user recovery target buffered if `PumpDriver` was momentarily borrowed (`R2-05`).
    pub pending_recovery_target: RefCell<Option<PendingRecoveryTarget>>,
    /// True while persisted pinned/tab local IDs are still awaiting `PinnedThreadsHydrated` (`F6`, `R2-06`).
    pub pending_initial_hydration: RefCell<bool>,
    /// Set when the Core command channel reports `CommandSendError::Disconnected`; halts automatic
    /// backpressure retry timer spinning while preserving pending writes until reconnect (`P2-03`).
    pub transport_disconnected: RefCell<bool>,
    /// Set when the Core event subscription channel closes (`D12`), preventing futile read-only
    /// rescans that can never receive a reply.
    pub event_channel_closed: RefCell<bool>,
    /// Monotonic guard generation incremented every recovery cycle scheduling hydration (`R2-06`).
    pub hydration_guard_gen: RefCell<u64>,
    /// True when launched explicitly in blank new-thread mode (suppresses startup active-tab load,
    /// `R2-06`, `P2-06`).
    ///
    /// Note: `LaunchConfig` currently has no `--new-thread` CLI flag; wire any future startup flag
    /// through [`UiStore::with_start_in_new_thread_mode`] / [`UiStore::set_start_in_new_thread_mode`].
    pub start_in_new_thread_mode: RefCell<bool>,
    /// True once startup active-tab transcript auto-load has been evaluated (`R2-06`).
    pub startup_active_tab_loaded: RefCell<bool>,
    /// True in automation / replay / benchmark CLI runs where background telemetry polling must stay off (`F6`).
    pub automation_disable_polling: RefCell<bool>,
    /// Last displayed memory telemetry digest used to suppress redundant `monitor_rev` bumps (`F6`).
    pub last_monitor_digest: RefCell<Option<MonitorDisplayDigest>>,
    pub event_observers: Rc<EventObserverRegistry>,
    pub intent_handlers: Rc<IntentHandlerRegistry>,
    /// Composable multi-slot preflight reviewer shared across `210` & `211` (`Prep-B`).
    pub composite_preflight_review: Rc<CompositePreflightReviewPort>,
    /// Revalidation callback registry notifying `208` when `210`/`211` finish async review (`Prep-B`).
    pub preflight_revalidate: Rc<PreflightRevalidateRegistry>,
    /// Shared terminal outcome bus for all tracked local and remote page requests (`B01` / `B02`).
    pub page_outcomes: PageOutcomeBus,
    /// Shared cancellation/eviction bus for preflight request contexts (`N01`).
    pub preflight_cancelled: PreflightCancelBus,
    pub preflight_review: RefCell<Rc<dyn PreflightReviewPort>>,
    /// Unclipped full-window narrow-screen (`640–759 DIP`) sidebar overlay port (`Prep-C`, `206`).
    pub narrow_sidebar_overlay: RefCell<Option<Rc<dyn NarrowSidebarOverlayPort>>>,
    /// Cross-domain composer draft extra snapshot & cleanup bridge registered by `208` (`P1-11`).
    pub composer_draft_bridge: RefCell<Option<Rc<dyn ComposerDraftBridgePort>>>,
    pub settings_close_interceptors: Rc<SettingsCloseInterceptorRegistry>,
    pub focus_consumers: Rc<FocusRegionConsumerRegistry>,
    pub tray_tx: RefCell<Option<flume::Sender<TrayCommand>>>,
    pub pump_flush_hook: RefCell<Option<Rc<dyn Fn()>>>,
    pub backpressure_retry_hook: RefCell<Option<Rc<dyn Fn()>>>,
    pub restore_workbench_hook: RefCell<Option<Rc<dyn Fn()>>>,
    pub recovery_target_hook: RefCell<Option<RecoveryTargetHook>>,
    pub recovery_validator_hook: RefCell<Option<Rc<dyn Fn(&RecoveryCommandMeta) -> bool>>>,
    pub recovery_accepted_hook: RefCell<Option<Rc<dyn Fn(&RecoveryCommandMeta)>>>,
    pub recovery_backpressured_hook: RefCell<Option<Rc<dyn Fn(&RecoveryCommandMeta)>>>,
    pub recovery_failure_hook: RefCell<Option<Rc<dyn Fn(&str, &str)>>>,
    /// Read-only query hook returning the active `AwaitingActiveThreadReload` metadata so ordinary
    /// `SelectThread` / `OpenRemoteThread` switches mid-recovery share unified acceptance and
    /// backpressure tracking (`R2-05`).
    pub recovery_active_reload_meta_hook:
        RefCell<Option<Rc<dyn Fn(&UiStore) -> Option<RecoveryCommandMeta>>>>,
    /// Triggers a controlled `LoadInitialState` recovery resync when the user issues a fresh read
    /// while `unconfirmed_live_channel_lag` is armed after an unconfirmed recovery abort (`R2-04`).
    pub read_resync_hook: RefCell<Option<Rc<dyn Fn(&UiStore)>>>,
    /// Arms a single-use `Idle` `PinnedThreadsHydrated` permit inside `RecoveryCoordinator` strictly
    /// when a solicited interaction-reconcile `HydratePinnedThreads` is accepted by Core (`C04`).
    pub solicited_hydrate_accepted_hook: RefCell<Option<Rc<dyn Fn(u64)>>>,
    /// Target-scoped variant arming a [`SolicitedHydratePermit`] inside `RecoveryCoordinator` (`E04`).
    pub solicited_hydrate_permit_accepted_hook: RefCell<Option<Rc<dyn Fn(SolicitedHydratePermit)>>>,
    pub toast_expiry_hook: RefCell<Option<Rc<dyn Fn(u64, Duration)>>>,
    /// Structured observable outcome of the graceful shutdown sequence (`R2-01`).
    pub shutdown_report: RefCell<Option<ShutdownReport>>,
    /// Single testable final `Quit` exit hook (defaults to `nsh_core::element::desktop::quit()`, `R2-01`).
    pub quit_executor: RefCell<Option<Rc<dyn Fn()>>>,
    /// Single testable `shutdown_core` runner (defaults to off-engine `runtime::shutdown_core()`, `R2-01`).
    pub core_shutdown_runner: RefCell<Option<Rc<dyn Fn() -> bool>>>,
    pub shutdown_core_executed: RefCell<bool>,
    pub quit_emitted: RefCell<bool>,
    pub shutdown_closing: RefCell<bool>,
    pub explicit_exit_requested: RefCell<bool>,
    pub lifecycle_mode_explicit: RefCell<bool>,
    pub initial_state_loaded: RefCell<bool>,
    pub startup_retry_dispatched: RefCell<bool>,
    pub cold_start_auto_open_checked: RefCell<bool>,
    reveal_request_seq: RefCell<u64>,
    request_generation_seq: RefCell<u64>,
    /// Test-only command transport override allowing deterministic bounded-channel tests of
    /// `handle_intent`, `begin_graceful_quit`, `PumpDriver`, and backpressure without SQLite.
    #[cfg(test)]
    pub(crate) command_sink: RefCell<
        Option<
            Rc<
                dyn Fn(
                    workbench_core::command::UiCommand,
                ) -> Result<
                    workbench_core::command::SendDisposition,
                    workbench_core::command::CommandSendError,
                >,
            >,
        >,
    >,
}

impl UiStore {
    /// Constructs a new [`UiStore`] under the current NSH reactive owner.
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        model: WorkbenchStore,
        core: Option<Arc<CoreHandle>>,
        preferences: UiPreferences,
        theme_mode: ThemeMode,
        chrome_mode: WindowChromeMode,
        initial_width: f32,
        initial_height: f32,
        sidebar_collapsed: bool,
        right_panel_override: Option<bool>,
        background_host_mode: bool,
        lifecycle_mode_explicit: bool,
    ) -> Self {
        Self::new_with_options(
            model,
            core,
            preferences,
            theme_mode,
            chrome_mode,
            RightPanelTab::Session,
            initial_width,
            initial_height,
            sidebar_collapsed,
            right_panel_override,
            background_host_mode,
            lifecycle_mode_explicit,
            false,
        )
    }

    /// Constructs a new [`UiStore`] with explicit CLI `initial_tab` and `automation_disable_polling`.
    #[allow(clippy::too_many_arguments)]
    pub fn new_with_options(
        mut model: WorkbenchStore,
        core: Option<Arc<CoreHandle>>,
        preferences: UiPreferences,
        theme_mode: ThemeMode,
        chrome_mode: WindowChromeMode,
        initial_tab: RightPanelTab,
        initial_width: f32,
        initial_height: f32,
        sidebar_collapsed: bool,
        right_panel_override: Option<bool>,
        background_host_mode: bool,
        lifecycle_mode_explicit: bool,
        automation_disable_polling: bool,
    ) -> Self {
        let app_owner = Owner::current();
        sync_model_retention_sets(&mut model, &preferences);

        let mut layout = LayoutState::new(chrome_mode);
        layout.sidebar_user_open = !sidebar_collapsed;
        layout.right_panel_tab = initial_tab;
        if let Some(w) = preferences.sidebar_width {
            layout.sidebar_desired_width = Some(w as f32);
        }
        if let Some(w) = preferences.main_content_width {
            layout.main_content_desired_width = Some(w as f32);
        }
        match right_panel_override {
            Some(true) => layout.ensure_right_panel_visible(initial_width),
            Some(false) => layout.close_right_panel(initial_width),
            // F7 / P1-1: without explicit CLI/user override, stay initially closed WITHOUT
            // writing `right_panel_user_open = Some(false)` so the one-shot cold-start
            // `vw >= 1560 && has_pending` check in `maybe_apply_cold_start_right_panel` stays armed.
            None => {
                layout.right_panel_narrow_suppressed = false;
                layout.right_panel_user_open = None;
                if initial_width < 760.0 {
                    layout.active_drawer = None;
                }
            }
        }
        let right_open = match right_panel_override {
            Some(_) => {
                layout
                    .metrics(initial_width, initial_height)
                    .right_panel_visible
            }
            None => false,
        };
        let initial_route = RightPanelRoute::from_tab(
            initial_tab,
            ReviewSubTab::Pending,
            FilesSubTab::Library,
            SessionSubTab::Context,
        );

        let active_thread = if let Some(remote) = model.active_remote_thread.as_ref() {
            ActiveThreadSignal::remote(remote.host_id.clone(), remote.summary.thread_id.clone())
        } else if let Some(tid) = model.active_thread_id.as_ref() {
            ActiveThreadSignal::local(tid.clone())
        } else {
            ActiveThreadSignal::default()
        };

        let signals = DomainSignals::new(
            theme_mode,
            initial_width,
            initial_height,
            sidebar_collapsed,
            right_open,
            background_host_mode,
        );
        signals.active_thread.set(active_thread);
        signals.right_panel_route.set(initial_route);

        let mut rows = RowStore::new(app_owner);
        if let Some(active) = model.active_thread() {
            let keys: Vec<RowKey> = active
                .transcript
                .iter()
                .map(|item| RowKey::local(active.id.clone(), item.id().to_string()))
                .collect();
            rows.sync_thread_keys(Origin::Local, active.id.clone(), keys);
        }

        let mut session_tabs = SessionTabsState::default();
        session_tabs.sync_from_preferences(&preferences);

        let needs_hydration =
            !crate::bridge::ingress::collect_local_hydration_ids(&preferences).is_empty();
        let composite_preflight_review = Rc::new(CompositePreflightReviewPort::new());
        let preflight_port: Rc<dyn PreflightReviewPort> =
            Rc::clone(&composite_preflight_review) as Rc<dyn PreflightReviewPort>;

        Self {
            app_owner,
            model: RefCell::new(model),
            signals,
            rows: RefCell::new(rows),
            core,
            preferences: signal(preferences),
            toast: RefCell::new(ToastController::default()),
            focus_rings: RefCell::new(FocusRingRegistry::new()),
            metrics: RefCell::new(PumpMetrics::default()),
            layout: RefCell::new(layout),
            chrome_mode,
            initial_tab,
            overlays: RefCell::new(OverlayFlags::default()),
            session_tabs: RefCell::new(session_tabs),
            settings_coordinator: RefCell::new(SettingsOpenCoordinator::default()),
            settings_window_ref: RefCell::new(None),
            pending_backpressure: RefCell::new(Vec::new()),
            exhausted_backpressure: RefCell::new(Vec::new()),
            transport_disconnected: RefCell::new(false),
            event_channel_closed: RefCell::new(false),
            codex_rate_limits: RefCell::new(None),
            watchdog_alerts: RefCell::new(Vec::new()),
            btw_streams: RefCell::new(BTreeMap::new()),
            transient: RefCell::new(TransientPayloads::default()),
            needs_page_reload: RefCell::new(BTreeSet::new()),
            dirty_draft_owners: RefCell::new(BTreeMap::new()),
            confirmed_draft_versions: RefCell::new(BTreeMap::new()),
            draft_save_waiters: RefCell::new(Vec::new()),
            active_search: RefCell::new(None),
            search_coordinator: RefCell::new(SearchCoordinatorState::default()),
            active_page_request: RefCell::new(None),
            page_coordinator: RefCell::new(PageCoordinatorState::default()),
            latest_selection: RefCell::new(None),
            pending_thread_create: RefCell::new(None),
            unresolved_expired_remote_creates: RefCell::new(BTreeMap::new()),
            reconciled_expired_remote_ids: RefCell::new(ReconciledExpiredRemoteIdRing::default()),
            in_flight_remote_opens: RefCell::new(HashSet::new()),
            accepted_remote_opens: RefCell::new(HashMap::new()),
            accepted_remote_open_order: RefCell::new(VecDeque::new()),
            evicted_remote_open_keys: RefCell::new(BoundedRemoteKeyRing::default()),
            opened_unclosed_streams: RefCell::new(HashMap::new()),
            opened_unclosed_stream_order: RefCell::new(VecDeque::new()),
            uncertain_opened_streams: RefCell::new(BoundedRemoteKeyRing::default()),
            remote_stream_mirror_uncertain: Cell::new(false),
            backpressured_remote_opens: RefCell::new(HashMap::new()),
            pending_effect_remote_opens: RefCell::new(HashMap::new()),
            paired_peers_authoritative: Cell::new(false),
            pending_recovery_target: RefCell::new(None),
            pending_initial_hydration: RefCell::new(needs_hydration),
            hydration_guard_gen: RefCell::new(u64::from(needs_hydration)),
            start_in_new_thread_mode: RefCell::new(false),
            startup_active_tab_loaded: RefCell::new(false),
            automation_disable_polling: RefCell::new(automation_disable_polling),
            last_monitor_digest: RefCell::new(None),
            event_observers: Rc::new(EventObserverRegistry::new()),
            intent_handlers: Rc::new(IntentHandlerRegistry::new()),
            composite_preflight_review,
            preflight_revalidate: Rc::new(PreflightRevalidateRegistry::new()),
            page_outcomes: PageOutcomeBus::new(),
            preflight_cancelled: PreflightCancelBus::new(),
            preflight_review: RefCell::new(preflight_port),
            narrow_sidebar_overlay: RefCell::new(None),
            composer_draft_bridge: RefCell::new(None),
            settings_close_interceptors: Rc::new(SettingsCloseInterceptorRegistry::new()),
            focus_consumers: Rc::new(FocusRegionConsumerRegistry::new()),
            tray_tx: RefCell::new(None),
            pump_flush_hook: RefCell::new(None),
            backpressure_retry_hook: RefCell::new(None),
            restore_workbench_hook: RefCell::new(None),
            recovery_target_hook: RefCell::new(None),
            recovery_validator_hook: RefCell::new(None),
            recovery_accepted_hook: RefCell::new(None),
            recovery_backpressured_hook: RefCell::new(None),
            recovery_failure_hook: RefCell::new(None),
            recovery_active_reload_meta_hook: RefCell::new(None),
            read_resync_hook: RefCell::new(None),
            solicited_hydrate_accepted_hook: RefCell::new(None),
            solicited_hydrate_permit_accepted_hook: RefCell::new(None),
            toast_expiry_hook: RefCell::new(None),
            shutdown_report: RefCell::new(None),
            quit_executor: RefCell::new(None),
            core_shutdown_runner: RefCell::new(None),
            shutdown_core_executed: RefCell::new(false),
            quit_emitted: RefCell::new(false),
            shutdown_closing: RefCell::new(false),
            explicit_exit_requested: RefCell::new(false),
            lifecycle_mode_explicit: RefCell::new(lifecycle_mode_explicit),
            initial_state_loaded: RefCell::new(false),
            startup_retry_dispatched: RefCell::new(false),
            cold_start_auto_open_checked: RefCell::new(false),
            reveal_request_seq: RefCell::new(0),
            request_generation_seq: RefCell::new(0),
            #[cfg(test)]
            command_sink: RefCell::new(None),
        }
    }

    /// Explicit startup builder configuring blank new-thread boot mode (`R2-06`, `P2-06`).
    pub fn with_start_in_new_thread_mode(self, enabled: bool) -> Self {
        *self.start_in_new_thread_mode.borrow_mut() = enabled;
        self
    }

    /// Returns whether `(host_id, shared_workspace_id, thread_id)` has already been consumed by
    /// expired-remote-create reconciliation or disambiguation (`R2-03`).
    pub fn is_reconciled_expired_remote_id(
        &self,
        host_id: &str,
        shared_workspace_id: &str,
        thread_id: &str,
    ) -> bool {
        self.reconciled_expired_remote_ids.borrow().contains(&(
            host_id.to_owned(),
            shared_workspace_id.to_owned(),
            thread_id.to_owned(),
        ))
    }

    /// Records `(host_id, shared_workspace_id, thread_id)` as consumed for expired-remote-create
    /// reconciliation/disambiguation with a bounded deterministic FIFO cap
    /// (`MAX_RECONCILED_EXPIRED_REMOTE_IDS`, `R3 P2-2`).
    pub fn record_reconciled_expired_remote_id(
        &self,
        host_id: &str,
        shared_workspace_id: &str,
        thread_id: &str,
    ) {
        self.reconciled_expired_remote_ids.borrow_mut().insert(
            (
                host_id.to_owned(),
                shared_workspace_id.to_owned(),
                thread_id.to_owned(),
            ),
            MAX_RECONCILED_EXPIRED_REMOTE_IDS,
        );
    }

    /// Updates blank new-thread boot mode before initial snapshot processing (`R2-06`, `P2-06`).
    pub fn set_start_in_new_thread_mode(&self, enabled: bool) {
        *self.start_in_new_thread_mode.borrow_mut() = enabled;
    }

    /// Generates the next monotonic request ID for [`crate::contracts::RevealAnnotationRequest`]
    /// or [`crate::contracts::PreflightReviewRequest`].
    pub fn next_reveal_request_id(&self) -> u64 {
        let mut seq = self.reveal_request_seq.borrow_mut();
        *seq = seq.saturating_add(1);
        *seq
    }

    /// Generates the next monotonic request generation for search/page/selection ownership (`F4`).
    pub fn next_request_generation(&self) -> u64 {
        let mut seq = self.request_generation_seq.borrow_mut();
        *seq = seq.saturating_add(1);
        *seq
    }

    /// Synchronizes `self.preferences` Signal from the single authoritative
    /// `theme/preferences.rs` state (`P1-7`).
    pub fn sync_preferences_from_authoritative(&self) -> UiPreferences {
        let authoritative = current_ui_preferences();
        self.preferences.set(authoritative.clone());
        sync_model_retention_sets(&mut self.model.borrow_mut(), &authoritative);
        authoritative
    }

    /// Re-arms hydration protection for a new recovery cycle whenever persisted pins or tabs
    /// require `PinnedThreadsHydrated` before tab pruning (`R2-06`).
    pub fn arm_hydration_guard(&self, prefs: &UiPreferences) -> bool {
        let needs = !crate::bridge::ingress::collect_local_hydration_ids(prefs).is_empty();
        if needs {
            let mut guard_gen = self.hydration_guard_gen.borrow_mut();
            *guard_gen = guard_gen.saturating_add(1);
        }
        *self.pending_initial_hydration.borrow_mut() = needs;
        needs
    }

    /// Single authoritative session-tab open & activate mutation (`R2-06`):
    /// mutates `UiPreferences` once (tail-append, max 64 cap) and derives `preferences`,
    /// `session_tabs`, and `model` retention sets from that exact snapshot so memory and disk
    /// never diverge in order, set membership, or active key.
    pub fn open_and_activate_session_tab(&self, key: String) -> bool {
        let mut accepted = false;
        update_ui_preferences_if_changed(|prefs| {
            let clean = key.trim().to_owned();
            if clean.is_empty() || clean == crate::shell::session_tabs::DRAFT_TAB_KEY {
                return false;
            }
            let already_present = prefs.session_tabs.iter().any(|k| k == &clean);
            let opened = if already_present {
                true
            } else {
                prefs.open_session_tab(clean.clone(), None)
            };
            accepted = opened;
            if !opened {
                return false;
            }
            let active_changed = prefs.set_session_tab_active(Some(clean));
            !already_present || active_changed
        });
        let synced = self.sync_preferences_from_authoritative();
        self.session_tabs
            .borrow_mut()
            .sync_from_preferences(&synced);
        accepted
    }

    /// Returns the latest non-ready preflight review bound to a real `SendDraft` `request_id` (`Prep-B`).
    pub fn pending_preflight_review(&self) -> Option<PendingPreflightReview> {
        self.transient.borrow().pending_preflight_review.clone()
    }

    /// Clears the active pending preflight review snapshot (`Prep-B`).
    pub fn clear_pending_preflight_review(&self) -> bool {
        self.transient
            .borrow_mut()
            .pending_preflight_review
            .take()
            .is_some()
    }

    /// Advances `local_new_draft_generation` and clears any staged local Codex new-thread
    /// permission (`WO-209b`, `P0-01`).
    pub fn invalidate_local_new_draft_permission(&self) -> u64 {
        let mut tr = self.transient.borrow_mut();
        tr.local_new_draft_generation = tr.local_new_draft_generation.saturating_add(1);
        tr.staged_local_codex_permission = None;
        tr.local_new_draft_generation
    }

    /// Returns the current monotonic `local_new_draft_generation` (`WO-209b`, `P0-01`).
    pub fn local_new_draft_generation(&self) -> u64 {
        self.transient.borrow().local_new_draft_generation
    }

    /// Clears `staged_local_codex_permission` without advancing generation (`WO-209b`, `P0-01`).
    pub fn clear_staged_local_codex_permission(&self) -> bool {
        self.transient
            .borrow_mut()
            .staged_local_codex_permission
            .take()
            .is_some()
    }

    /// Records an authoritative `handle_submit_draft` dispatch outcome receipt (`WO-209b`, `P1-05`).
    pub fn record_submit_dispatch_receipt(
        &self,
        outcome: SubmitDispatchOutcome,
    ) -> SubmitDispatchReceipt {
        let mut tr = self.transient.borrow_mut();
        tr.submit_dispatch_seq = tr.submit_dispatch_seq.saturating_add(1);
        let receipt = SubmitDispatchReceipt {
            dispatch_seq: tr.submit_dispatch_seq,
            outcome,
        };
        tr.last_submit_dispatch_receipt = Some(receipt.clone());
        receipt
    }

    /// Registers `208`'s [`ComposerDraftBridgePort`] (`P1-11`).
    pub fn set_composer_draft_bridge(&self, port: Rc<dyn ComposerDraftBridgePort>) {
        *self.composer_draft_bridge.borrow_mut() = Some(port);
    }

    /// Reads composer-local extras for `draft_key` without holding a `RefCell` borrow across calls (`P1-11`).
    pub fn composer_extra_snapshot(&self, draft_key: &str) -> ComposerExtraSnapshot {
        let port = self.composer_draft_bridge.borrow().clone();
        port.map(|p| p.snapshot_for(self, draft_key))
            .unwrap_or_default()
    }

    /// Clears composer-local extras for `draft_key` without holding a `RefCell` borrow across calls (`P1-11`).
    pub fn clear_composer_extras(&self, draft_key: &str) {
        let port = self.composer_draft_bridge.borrow().clone();
        if let Some(p) = port {
            p.clear_extras_for(self, draft_key);
        }
    }

    /// Registers an immutable [`PreflightRequestContext`] keyed by `ctx.request_id` (`P1-01`, `N01`).
    /// Capacity is bounded at 512 entries; evicting the oldest entry notifies [`Self::preflight_cancelled`].
    pub fn register_preflight_context(&self, ctx: PreflightRequestContext) {
        let evicted_id = {
            let mut tr = self.transient.borrow_mut();
            let evicted = if !tr.preflight_request_contexts.contains_key(&ctx.request_id)
                && tr.preflight_request_contexts.len() >= 512
                && let Some(&oldest_id) = tr.preflight_request_contexts.keys().min()
            {
                tr.preflight_request_contexts.remove(&oldest_id);
                Some(oldest_id)
            } else {
                None
            };
            tr.preflight_request_contexts.insert(ctx.request_id, ctx);
            evicted
        };
        if let Some(evicted_id) = evicted_id {
            self.preflight_cancelled.notify(self, evicted_id);
        }
    }

    /// Looks up the registered [`PreflightRequestContext`] for `request_id` (`P1-01`).
    pub fn preflight_context(&self, request_id: u64) -> Option<PreflightRequestContext> {
        self.transient
            .borrow()
            .preflight_request_contexts
            .get(&request_id)
            .cloned()
    }

    /// Removes and returns the [`PreflightRequestContext`] for `request_id` (`P1-01`, `N01`),
    /// broadcasting cancellation via [`Self::preflight_cancelled`] once the borrow is released.
    pub fn remove_preflight_context(&self, request_id: u64) -> Option<PreflightRequestContext> {
        let removed = self
            .transient
            .borrow_mut()
            .preflight_request_contexts
            .remove(&request_id);
        if removed.is_some() {
            self.preflight_cancelled.notify(self, request_id);
        }
        removed
    }

    /// Returns `true` when either a live `CoreHandle` or a test command sink is installed.
    pub fn has_live_transport(&self) -> bool {
        if self.core.is_some() {
            return true;
        }
        #[cfg(test)]
        if self.command_sink.borrow().is_some() {
            return true;
        }
        false
    }

    /// Atomically acquires the shared interaction submission lock for `key` (`P1-07`).
    /// Returns `false` if `key` is already `InFlight`; transitions `None | Failed -> InFlight` and returns `true`.
    pub fn begin_interaction_submission(&self, key: SharedInteractionKey) -> bool {
        self.begin_interaction_submission_with_token(key).is_some()
    }

    /// Atomically acquires the shared interaction submission lock for `key` with explicit `kind`
    /// (`Approval` vs `Question`) and returns its unique monotonic `attempt_seq` token (`C05`).
    /// Returns `None` if already `InFlight`.
    pub fn begin_interaction_submission_typed(
        &self,
        key: SharedInteractionKey,
        kind: SharedInteractionKind,
    ) -> Option<u64> {
        let mut tr = self.transient.borrow_mut();
        if matches!(
            tr.shared_interaction_submissions.get(&key),
            Some(SharedSubmissionState::InFlight)
        ) {
            return None;
        }
        tr.approval_attempt_seq = tr.approval_attempt_seq.saturating_add(1);
        let token = tr.approval_attempt_seq;
        tr.accepted_interaction_attempts.remove(&key);
        tr.uncertain_accepted_interactions.remove(&key);
        if let Some(ref h) = key.host_id {
            tr.reconcile_remote_write_counters_for(h, &key.thread_id);
        }
        tr.shared_interaction_submissions
            .insert(key.clone(), SharedSubmissionState::InFlight);
        tr.shared_interaction_kinds.insert(key.clone(), kind);
        tr.shared_interaction_attempt_tokens.insert(key, token);
        Some(token)
    }

    /// Atomically acquires the shared interaction submission lock for `key` (defaulting to
    /// [`SharedInteractionKind::Approval`]) and returns its unique monotonic `attempt_seq` token (`P1-1`).
    /// Returns `None` if already `InFlight`.
    pub fn begin_interaction_submission_with_token(
        &self,
        key: SharedInteractionKey,
    ) -> Option<u64> {
        self.begin_interaction_submission_typed(key, SharedInteractionKind::Approval)
    }

    /// Returns `true` when `key` is an accepted in-flight interaction marked outcome-uncertain
    /// awaiting authoritative state verification (`C06`, `C07`).
    pub fn is_interaction_uncertain(&self, key: &SharedInteractionKey) -> bool {
        let tr = self.transient.borrow();
        matches!(
            tr.shared_interaction_submissions.get(key),
            Some(SharedSubmissionState::InFlight)
        ) && tr.uncertain_accepted_interactions.contains_key(key)
    }

    /// Returns the tracked [`SharedInteractionKind`] for `key`, if any (`C05`).
    pub fn interaction_kind(&self, key: &SharedInteractionKey) -> Option<SharedInteractionKind> {
        self.transient
            .borrow()
            .shared_interaction_kinds
            .get(key)
            .copied()
    }

    /// Allocates a fresh monotonic reconciliation ticket (`C04`, `C06`).
    pub fn next_reconcile_ticket(&self) -> u64 {
        let mut tr = self.transient.borrow_mut();
        tr.reconcile_ticket_seq = tr.reconcile_ticket_seq.saturating_add(1);
        tr.reconcile_ticket_seq
    }

    /// Records a Core-accepted solicited `HydratePinnedThreads` ticket and notifies the pump hook
    /// so `RecoveryCoordinator` grants exactly one protected `Idle` permit (`C04`).
    pub fn record_accepted_solicited_hydrate_ticket(&self, ticket: u64) {
        self.transient
            .borrow_mut()
            .accepted_solicited_hydrate_tickets
            .push_back(ticket);
        if let Some(hook) = self.solicited_hydrate_accepted_hook.borrow().clone() {
            hook(ticket);
        }
    }

    /// Records a target-scoped Core-accepted solicited `HydratePinnedThreads` permit (`E04`)
    /// and arms the corresponding permit inside `RecoveryCoordinator`.
    pub fn record_accepted_solicited_hydrate_permit(&self, ticket: u64, thread_ids: Vec<String>) {
        let permit = SolicitedHydratePermit {
            ticket,
            remaining_thread_ids: thread_ids.into_iter().collect(),
        };
        {
            let mut tr = self.transient.borrow_mut();
            tr.accepted_solicited_hydrate_permits
                .push_back(permit.clone());
            tr.accepted_solicited_hydrate_tickets.push_back(ticket);
        }
        if let Some(hook) = self.solicited_hydrate_permit_accepted_hook.borrow().clone() {
            hook(permit);
        } else if let Some(hook) = self.solicited_hydrate_accepted_hook.borrow().clone() {
            hook(ticket);
        }
    }

    /// Synchronizes `accepted_solicited_hydrate_permits` after `PumpDriver`'s `RecoveryCoordinator`
    /// already matched `(ticket, covered)` for the current `PinnedThreadsHydrated` frame (`E04`).
    pub fn sync_consume_solicited_hydrate_permit(&self, ticket: u64, covered: &BTreeSet<String>) {
        let mut tr = self.transient.borrow_mut();
        if let Some(pos) = tr
            .accepted_solicited_hydrate_permits
            .iter()
            .position(|p| p.ticket == ticket)
        {
            let became_empty =
                if let Some(permit) = tr.accepted_solicited_hydrate_permits.get_mut(pos) {
                    for id in covered {
                        permit.remaining_thread_ids.remove(id);
                    }
                    permit.remaining_thread_ids.is_empty()
                } else {
                    false
                };
            if became_empty {
                tr.accepted_solicited_hydrate_permits.remove(pos);
                if let Some(tpos) = tr
                    .accepted_solicited_hydrate_tickets
                    .iter()
                    .position(|&t| t == ticket)
                {
                    tr.accepted_solicited_hydrate_tickets.remove(tpos);
                }
            }
        } else if let Some(tpos) = tr
            .accepted_solicited_hydrate_tickets
            .iter()
            .position(|&t| t == ticket)
        {
            tr.accepted_solicited_hydrate_tickets.remove(tpos);
        }
    }

    /// Completely removes a finished or errored solicited hydration permit `ticket` from BOTH
    /// `accepted_solicited_hydrate_permits` and `accepted_solicited_hydrate_tickets` (`M02`,
    /// `M04`, `N11`: never leaves un-dispatched remnants in `UiStore`).
    pub fn remove_solicited_hydrate_permit_completely(&self, ticket: u64) {
        let mut tr = self.transient.borrow_mut();
        tr.accepted_solicited_hydrate_permits
            .retain(|p| p.ticket != ticket);
        tr.accepted_solicited_hydrate_tickets
            .retain(|&t| t != ticket);
    }

    /// Fallback target-scoped permit matcher used when `reduce()` is called directly without
    /// `PumpDriver` (`E04`): matches ONLY permits whose `remaining_thread_ids` intersect
    /// `hydrated_ids` (or consumes the front permit on an empty hydration response).
    pub fn consume_matching_solicited_hydrate_permit(
        &self,
        hydrated_ids: &[String],
    ) -> Option<(u64, Vec<String>)> {
        let mut tr = self.transient.borrow_mut();
        if tr.accepted_solicited_hydrate_permits.is_empty() {
            if let Some(ticket) = tr.accepted_solicited_hydrate_tickets.pop_front() {
                return Some((ticket, hydrated_ids.to_vec()));
            }
            return None;
        }
        if hydrated_ids.is_empty() {
            let permit = tr.accepted_solicited_hydrate_permits.pop_front()?;
            if let Some(tpos) = tr
                .accepted_solicited_hydrate_tickets
                .iter()
                .position(|&t| t == permit.ticket)
            {
                tr.accepted_solicited_hydrate_tickets.remove(tpos);
            }
            return Some((
                permit.ticket,
                permit.remaining_thread_ids.into_iter().collect(),
            ));
        }
        let pos = tr.accepted_solicited_hydrate_permits.iter().position(|p| {
            hydrated_ids
                .iter()
                .any(|id| p.remaining_thread_ids.contains(id))
        })?;
        let mut covered = Vec::new();
        let ticket = {
            let permit = tr.accepted_solicited_hydrate_permits.get_mut(pos)?;
            for id in hydrated_ids {
                if permit.remaining_thread_ids.remove(id) {
                    covered.push(id.clone());
                }
            }
            permit.ticket
        };
        if tr
            .accepted_solicited_hydrate_permits
            .get(pos)
            .is_some_and(|p| p.remaining_thread_ids.is_empty())
        {
            tr.accepted_solicited_hydrate_permits.remove(pos);
            if let Some(tpos) = tr
                .accepted_solicited_hydrate_tickets
                .iter()
                .position(|&t| t == ticket)
            {
                tr.accepted_solicited_hydrate_tickets.remove(tpos);
            }
        }
        Some((ticket, covered))
    }

    /// Reclaims the oldest orphan solicited hydration permit when `Error("HydratePinnedThreads")`
    /// arrives (`E04`).
    pub fn reclaim_front_solicited_hydrate_permit(&self) {
        let mut tr = self.transient.borrow_mut();
        if let Some(permit) = tr.accepted_solicited_hydrate_permits.pop_front() {
            if let Some(tpos) = tr
                .accepted_solicited_hydrate_tickets
                .iter()
                .position(|&t| t == permit.ticket)
            {
                tr.accepted_solicited_hydrate_tickets.remove(tpos);
            }
        } else {
            let _ = tr.accepted_solicited_hydrate_tickets.pop_front();
        }
    }

    /// Clears lingering accepted local interaction locks for threads proved absent/inactive by an
    /// empty solicited `PinnedThreadsHydrated` reply (`E04`).
    pub fn clear_absent_local_thread_interactions(&self, thread_ids: &[String]) -> usize {
        if thread_ids.is_empty() {
            return 0;
        }
        let absent: BTreeSet<String> = {
            let model = self.model.borrow();
            thread_ids
                .iter()
                .filter(|tid| {
                    !model.threads.iter().any(|t| t.id == **tid)
                        && model
                            .viewing_archived_thread
                            .as_ref()
                            .is_none_or(|t| t.id != **tid)
                })
                .cloned()
                .collect()
        };
        if absent.is_empty() {
            return 0;
        }
        let to_clear: Vec<SharedInteractionKey> = self
            .transient
            .borrow()
            .accepted_interaction_attempts
            .keys()
            .filter(|k| k.host_id.is_none() && absent.contains(&k.thread_id))
            .cloned()
            .collect();
        self.apply_interaction_reconcile_decisions(to_clear, Vec::new())
    }

    /// Consumes the oldest Core-accepted solicited `HydratePinnedThreads` ticket (`C04`).
    pub fn take_accepted_solicited_hydrate_ticket(&self) -> Option<u64> {
        self.transient
            .borrow_mut()
            .accepted_solicited_hydrate_tickets
            .pop_front()
    }

    /// Clears all pending solicited hydration / remote reconcile open / local select tickets on
    /// disconnect or `Lagged` supersession (`C04`, `C06`, `E04`).
    pub fn clear_pending_solicited_reconcile_tickets(&self) {
        let mut tr = self.transient.borrow_mut();
        tr.accepted_solicited_hydrate_tickets.clear();
        tr.queued_solicited_hydrate_tickets.clear();
        tr.accepted_solicited_hydrate_permits.clear();
        tr.queued_solicited_hydrate_permits.clear();
        tr.current_frame_matched_hydrate_permit = None;
        tr.current_frame_hydrate_classified_by_pump = false;
        tr.current_frame_hydrate_confirmed_absent_ids.clear();
        tr.current_frame_hydrate_followup_ids = None;
        tr.current_frame_hydrate_error_classified_by_pump = None;
        tr.current_frame_partial_recovery_hydrate = false;
        tr.current_frame_recovery_absent_ids.clear();
        tr.current_frame_recovery_unconfirmed_exit = false;
        tr.reopening_active_remote_without_selection = None;
        tr.accepted_remote_reconcile_opens.clear();
        tr.queued_remote_reconcile_opens.clear();
        tr.deferred_remote_reconcile_tickets.clear();
        tr.deferred_wire_reconcile_snapshots.clear();
        tr.accepted_local_select_reconcile_tickets.clear();
    }

    /// Clears any temporary cold-start remote reopen marker once explicit selection changes
    /// or a remote view closes (`L11`).
    pub fn clear_reopening_remote_without_selection(&self) {
        self.transient
            .borrow_mut()
            .reopening_active_remote_without_selection = None;
    }

    /// Returns `true` strictly when the user is currently viewing remote thread `(host_id, thread_id)`
    /// (`E05`, `J12`: background reconciliation MUST NEVER issue `OpenRemoteThread` for a non-active view).
    pub fn is_currently_viewing_remote_thread(&self, host_id: &str, thread_id: &str) -> bool {
        if let Some(sel) = self.latest_selection.borrow().as_ref() {
            return sel.matches_remote(host_id, thread_id);
        }
        let model = self.model.borrow();
        if model.active_thread_id.is_some() {
            return false;
        }
        if model
            .active_remote_thread
            .as_ref()
            .is_some_and(|v| v.host_id == host_id && v.summary.thread_id == thread_id)
        {
            return true;
        }
        model.active_remote_thread.is_none()
            && self
                .transient
                .borrow()
                .reopening_active_remote_without_selection
                .as_ref()
                .is_some_and(|(h, t)| h == host_id && t == thread_id)
    }

    /// Defers remote reconciliation for `(host_id, thread_id)` until the user explicitly navigates
    /// back to that remote thread (`E05`, `J09`, `J10`).
    pub fn defer_remote_reconcile_ticket(&self, host_id: String, thread_id: String, ticket: u64) {
        let mut tr = self.transient.borrow_mut();
        let key = (host_id, thread_id);
        let prev = tr.deferred_remote_reconcile_tickets.get(&key).copied();
        let merged_t = prev.map_or(ticket, |old_t| old_t.max(ticket));
        tr.deferred_remote_reconcile_tickets.insert(key, merged_t);
        if let Some(old_t) = prev {
            let old_manual = tr.manual_reconcile_tickets.remove(&old_t);
            let new_manual = tr.manual_reconcile_tickets.remove(&ticket);
            if old_manual || new_manual {
                tr.manual_reconcile_tickets.insert(merged_t);
            }
        }
    }

    /// Consumes any deferred remote reconciliation ticket for `(host_id, thread_id)` (`E05`).
    pub fn take_deferred_remote_reconcile_ticket(
        &self,
        host_id: &str,
        thread_id: &str,
    ) -> Option<u64> {
        self.transient
            .borrow_mut()
            .deferred_remote_reconcile_tickets
            .remove(&(host_id.to_owned(), thread_id.to_owned()))
    }

    /// Returns `true` when `(host_id, thread_id)` currently has at least one uncertain accepted
    /// remote interaction (`E05`).
    pub fn has_uncertain_remote_interaction(&self, host_id: &str, thread_id: &str) -> bool {
        self.transient
            .borrow()
            .uncertain_accepted_interactions
            .keys()
            .any(|k| k.host_id.as_deref() == Some(host_id) && k.thread_id == thread_id)
    }

    /// Moves any backpressured remote reconcile open tickets for `(host_id, thread_id)` into
    /// `deferred_remote_reconcile_tickets` when the user switches to another session (`E05`, `J09`, `J10`).
    pub fn defer_queued_remote_reconcile_opens_for_target(&self, host_id: &str, thread_id: &str) {
        let key = (host_id.to_owned(), thread_id.to_owned());
        let mut tr = self.transient.borrow_mut();
        if let Some(queue) = tr.queued_remote_reconcile_opens.remove(&key)
            && !queue.is_empty()
        {
            let mut merged_t = tr
                .deferred_remote_reconcile_tickets
                .get(&key)
                .copied()
                .unwrap_or(0);
            let mut any_manual = merged_t > 0 && tr.manual_reconcile_tickets.remove(&merged_t);
            for t in queue {
                if tr.manual_reconcile_tickets.remove(&t) {
                    any_manual = true;
                }
                merged_t = merged_t.max(t);
            }
            tr.deferred_remote_reconcile_tickets.insert(key, merged_t);
            if any_manual {
                tr.manual_reconcile_tickets.insert(merged_t);
            }
        }
    }

    /// Re-arms a reconcile ticket at the front of `accepted_remote_reconcile_opens` with `skip = 0`
    /// when an earlier snapshot arrived while unsettled remote writes were still in flight (`E06`, `J09`).
    pub fn preserve_remote_reconcile_open_ticket(
        &self,
        host_id: String,
        thread_id: String,
        ticket: u64,
    ) {
        let mut tr = self.transient.borrow_mut();
        let coalesced = {
            let q = tr
                .accepted_remote_reconcile_opens
                .entry((host_id, thread_id))
                .or_default();
            if let Some((front_skip, front_ticket)) = q.front_mut()
                && *front_skip == 0
            {
                let old_t = *front_ticket;
                let merged_t = old_t.max(ticket);
                *front_ticket = merged_t;
                Some((old_t, merged_t))
            } else {
                if !q.iter().any(|(_, t)| *t == ticket) {
                    q.push_front((0, ticket));
                }
                None
            }
        };
        if let Some((old_t, merged_t)) = coalesced {
            let old_manual = tr.manual_reconcile_tickets.remove(&old_t);
            let new_manual = tr.manual_reconcile_tickets.remove(&ticket);
            if old_manual || new_manual {
                tr.manual_reconcile_tickets.insert(merged_t);
            }
        }
    }

    /// Marks `ticket` as an explicit user-triggered manual card refresh reconcile ticket (`G04`).
    pub fn record_manual_reconcile_ticket(&self, ticket: u64) {
        const MAX_MANUAL_RECONCILE_TICKETS: usize = 64;
        let mut tr = self.transient.borrow_mut();
        if tr.manual_reconcile_tickets.len() >= MAX_MANUAL_RECONCILE_TICKETS
            && let Some(&oldest) = tr.manual_reconcile_tickets.iter().min()
        {
            tr.manual_reconcile_tickets.remove(&oldest);
        }
        tr.manual_reconcile_tickets.insert(ticket);
    }

    /// Removes `ticket` from `manual_reconcile_tickets` when its remote reconcile open could not
    /// be dispatched (`J09`).
    pub fn remove_manual_reconcile_ticket(&self, ticket: u64) {
        self.transient
            .borrow_mut()
            .manual_reconcile_tickets
            .remove(&ticket);
    }

    /// Merges two remote reconcile tickets into `a.max(b)` while transferring any manual refresh
    /// privilege and purging both source ticket marks (`J09`, `J10`).
    pub fn merge_remote_reconcile_tickets(&self, a: u64, b: u64) -> u64 {
        let merged = a.max(b);
        let mut tr = self.transient.borrow_mut();
        let a_manual = tr.manual_reconcile_tickets.remove(&a);
        let b_manual = tr.manual_reconcile_tickets.remove(&b);
        if a_manual || b_manual {
            tr.manual_reconcile_tickets.insert(merged);
        }
        merged
    }

    /// Returns `true` when `(host_id, thread_id)` already has at least one Core-accepted in-flight
    /// remote interaction write (`E06`).
    pub fn has_accepted_remote_interaction_in_flight(
        &self,
        host_id: &str,
        thread_id: &str,
    ) -> bool {
        self.transient
            .borrow()
            .accepted_interaction_attempts
            .keys()
            .any(|k| k.host_id.as_deref() == Some(host_id) && k.thread_id == thread_id)
    }

    /// Returns `true` when `(host_id, thread_id)` has any accepted, backpressured, exhausted, or
    /// serialized remote interaction write pending (`E06`).
    pub fn has_pending_remote_interaction_for(&self, host_id: &str, thread_id: &str) -> bool {
        {
            let tr = self.transient.borrow();
            if tr
                .accepted_interaction_attempts
                .keys()
                .any(|k| k.host_id.as_deref() == Some(host_id) && k.thread_id == thread_id)
            {
                return true;
            }
            if tr
                .serialized_remote_interactions
                .iter()
                .find(|((h, t), _)| h == host_id && t == thread_id)
                .is_some_and(|(_, q)| !q.is_empty())
            {
                return true;
            }
        }
        let matches_cmd = |cmd: &UiCommand| {
            matches!(
                cmd,
                UiCommand::ResolveRemoteInteraction {
                    host_id: h,
                    thread_id: t,
                    ..
                } if h == host_id && t == thread_id
            )
        };
        self.pending_backpressure
            .borrow()
            .iter()
            .any(|e| matches_cmd(&e.command))
            || self
                .exhausted_backpressure
                .borrow()
                .iter()
                .any(|e| matches_cmd(&e.command))
    }

    /// Enqueues a remote interaction write behind an active write on `(host_id, thread_id)` so
    /// Core sees strictly one remote interaction write per `(host_id, thread_id)` at a time (`E06`).
    pub fn enqueue_serialized_remote_interaction(
        &self,
        host_id: String,
        thread_id: String,
        key: SharedInteractionKey,
        attempt_seq: u64,
        cmd: UiCommand,
    ) {
        let mut tr = self.transient.borrow_mut();
        tr.queued_approval_attempts
            .push_back((key.clone(), attempt_seq));
        tr.serialized_remote_interactions
            .entry((host_id, thread_id))
            .or_default()
            .push_back((key, attempt_seq, cmd));
    }

    /// Pops the next still-active serialized remote interaction write for `(host_id, thread_id)` (`E06`).
    pub fn take_next_serialized_remote_interaction(
        &self,
        host_id: &str,
        thread_id: &str,
    ) -> Option<(SharedInteractionKey, u64, UiCommand)> {
        let map_key = (host_id.to_owned(), thread_id.to_owned());
        let mut tr = self.transient.borrow_mut();
        let mut chosen = None;
        loop {
            let next = tr
                .serialized_remote_interactions
                .get_mut(&map_key)
                .and_then(VecDeque::pop_front);
            let Some((key, attempt_seq, cmd)) = next else {
                break;
            };
            let active = matches!(
                tr.shared_interaction_submissions.get(&key),
                Some(SharedSubmissionState::InFlight)
            ) && tr.shared_interaction_attempt_tokens.get(&key).copied()
                == Some(attempt_seq);
            if active {
                if let Some(pos) = tr
                    .queued_approval_attempts
                    .iter()
                    .position(|(k, tok)| k == &key && *tok == attempt_seq)
                {
                    tr.queued_approval_attempts.remove(pos);
                }
                chosen = Some((key, attempt_seq, cmd));
                break;
            }
        }
        if tr
            .serialized_remote_interactions
            .get(&map_key)
            .is_some_and(VecDeque::is_empty)
        {
            tr.serialized_remote_interactions.remove(&map_key);
        }
        chosen
    }

    /// Removes a queued unaccepted remote interaction from `serialized_remote_interactions` (`E06`).
    pub fn remove_serialized_remote_interaction(&self, key: &SharedInteractionKey) -> bool {
        let Some(ref host_id) = key.host_id else {
            return false;
        };
        let map_key = (host_id.clone(), key.thread_id.clone());
        let mut tr = self.transient.borrow_mut();
        let Some(queue) = tr.serialized_remote_interactions.get_mut(&map_key) else {
            return false;
        };
        let Some(pos) = queue.iter().position(|(k, _, _)| k == key) else {
            return false;
        };
        queue.remove(pos);
        if queue.is_empty() {
            tr.serialized_remote_interactions.remove(&map_key);
        }
        true
    }

    /// Drains and fails all serialized remote interactions belonging to any host in `hosts` (`E06`).
    pub fn drain_serialized_remote_interactions_for_hosts(
        &self,
        hosts: &[String],
        reason: &str,
    ) -> usize {
        if hosts.is_empty() {
            return 0;
        }
        let drained: Vec<(SharedInteractionKey, u64)> = {
            let mut tr = self.transient.borrow_mut();
            let matching_keys: Vec<(String, String)> = tr
                .serialized_remote_interactions
                .keys()
                .filter(|(h, _)| hosts.iter().any(|target| target == h))
                .cloned()
                .collect();
            let mut out = Vec::new();
            for mk in matching_keys {
                if let Some(q) = tr.serialized_remote_interactions.remove(&mk) {
                    for (k, tok, _) in q {
                        out.push((k, tok));
                    }
                }
            }
            out
        };
        let mut failed = 0usize;
        for (key, tok) in drained {
            if self.fail_interaction_submission_if_attempt(&key, tok, reason.to_owned()) {
                failed += 1;
            }
        }
        failed
    }

    /// Drains and fails all serialized remote interactions across every host (`E06`).
    pub fn drain_all_serialized_remote_interactions(&self, reason: &str) -> usize {
        let drained: Vec<(SharedInteractionKey, u64)> = {
            let mut tr = self.transient.borrow_mut();
            let all = std::mem::take(&mut tr.serialized_remote_interactions);
            let mut out = Vec::new();
            for (_, q) in all {
                for (k, tok, _) in q {
                    out.push((k, tok));
                }
            }
            out
        };
        let mut failed = 0usize;
        for (key, tok) in drained {
            if self.fail_interaction_submission_if_attempt(&key, tok, reason.to_owned()) {
                failed += 1;
            }
        }
        failed
    }

    /// Records the pre-mutation `shared_workspace_id` resolved for a `RemoteInteractionResolved`
    /// event before Core's model merge deletes `pending_interactions` (bounded 32 entries, `F09`).
    pub fn record_resolved_remote_interaction_workspace(
        &self,
        host_id: String,
        thread_id: String,
        interaction_id: String,
        shared_workspace_id: Option<String>,
    ) {
        const MAX_RESOLVED_REMOTE_WORKSPACES: usize = 32;
        let key = (host_id, thread_id, interaction_id);
        let mut tr = self.transient.borrow_mut();
        if !tr
            .last_resolved_remote_interaction_workspaces
            .contains_key(&key)
        {
            while tr.last_resolved_remote_interaction_workspaces.len()
                >= MAX_RESOLVED_REMOTE_WORKSPACES
            {
                if let Some(oldest) = tr
                    .last_resolved_remote_interaction_workspace_order
                    .pop_front()
                {
                    tr.last_resolved_remote_interaction_workspaces
                        .remove(&oldest);
                } else {
                    break;
                }
            }
            tr.last_resolved_remote_interaction_workspace_order
                .push_back(key.clone());
        }
        tr.last_resolved_remote_interaction_workspaces
            .insert(key, shared_workspace_id);
    }

    /// Reads the pre-mutation `shared_workspace_id` captured for `RemoteInteractionResolved` (`F09`).
    pub fn resolved_remote_interaction_workspace(
        &self,
        host_id: &str,
        thread_id: &str,
        interaction_id: &str,
    ) -> Option<Option<String>> {
        self.transient
            .borrow()
            .last_resolved_remote_interaction_workspaces
            .get(&(
                host_id.to_owned(),
                thread_id.to_owned(),
                interaction_id.to_owned(),
            ))
            .cloned()
    }

    /// Returns the number of currently Core-accepted unconsumed `OpenRemoteThread` calls for
    /// `(host_id, thread_id)` (`C06`).
    pub fn accepted_remote_opens_count(&self, host_id: &str, thread_id: &str) -> usize {
        self.accepted_remote_opens
            .borrow()
            .iter()
            .find(|((h, t), _)| h == host_id && t == thread_id)
            .map(|(_, c)| *c)
            .unwrap_or(0)
    }

    /// Records a Core-accepted remote reconcile `OpenRemoteThread` carrying `ticket` and the count
    /// of pre-existing in-flight opens (`skip_prior_opens`) that must drain before `ticket` activates (`C06`).
    pub fn record_accepted_remote_reconcile_open(
        &self,
        host_id: String,
        thread_id: String,
        skip_prior_opens: usize,
        ticket: u64,
    ) {
        let mut tr = self.transient.borrow_mut();
        // H12 + P2-4: Core cancels superseded `OpenRemoteThread` streams, so coalesce consecutive
        // `skip_prior_opens == 0` entries into the latest max ticket while preserving manual
        // refresh privilege if either ticket originated from manual card refresh.
        let coalesced = {
            let queue = tr
                .accepted_remote_reconcile_opens
                .entry((host_id, thread_id))
                .or_default();
            if skip_prior_opens == 0
                && let Some((last_skip, last_ticket)) = queue.back_mut()
                && *last_skip == 0
            {
                let old_t = *last_ticket;
                let merged_t = old_t.max(ticket);
                *last_ticket = merged_t;
                Some((old_t, merged_t))
            } else {
                queue.push_back((skip_prior_opens, ticket));
                None
            }
        };
        if let Some((old_t, merged_t)) = coalesced {
            let old_manual = tr.manual_reconcile_tickets.remove(&old_t);
            let new_manual = tr.manual_reconcile_tickets.remove(&ticket);
            if old_manual || new_manual {
                tr.manual_reconcile_tickets.insert(merged_t);
            }
        }
    }

    /// Consumes one arriving `RemoteThreadOpened(host_id, thread_id)` against pending reconcile
    /// opens: decrements `skip_prior_opens` for any entry waiting behind earlier opens, and yields
    /// `Some(ticket)` strictly when the front entry had `skip_prior_opens == 0` (`C06`).
    pub fn consume_remote_reconcile_open_ticket(
        &self,
        host_id: &str,
        thread_id: &str,
    ) -> Option<u64> {
        let key = (host_id.to_owned(), thread_id.to_owned());
        let mut tr = self.transient.borrow_mut();
        let queue = tr.accepted_remote_reconcile_opens.get_mut(&key)?;
        let mut activated = None;
        if let Some(&(skip, _)) = queue.front()
            && skip == 0
            && let Some((_, ticket)) = queue.pop_front()
        {
            activated = Some(ticket);
        }
        for (skip, _) in queue.iter_mut() {
            if *skip > 0 {
                *skip -= 1;
            }
        }
        if queue.is_empty() {
            tr.accepted_remote_reconcile_opens.remove(&key);
        }
        activated
    }

    /// Returns `true` when at least one backpressured remote reconcile `OpenRemoteThread` is
    /// waiting for `(host_id, thread_id)` (`C06`).
    pub fn has_queued_remote_reconcile_open(&self, host_id: &str, thread_id: &str) -> bool {
        let tr = self.transient.borrow();
        tr.queued_remote_reconcile_opens
            .iter()
            .find(|((h, t), _)| h == host_id && t == thread_id)
            .is_some_and(|(_, q)| !q.is_empty())
    }

    /// Clears queued and accepted remote reconcile open tickets for a specific `(host_id, thread_id)`
    /// (e.g. when a host becomes invalid and its navigation backpressure is pruned, `C06`).
    pub fn clear_remote_reconcile_opens_for_target(&self, host_id: &str, thread_id: &str) {
        let key = (host_id.to_owned(), thread_id.to_owned());
        let mut tr = self.transient.borrow_mut();
        tr.queued_remote_reconcile_opens.remove(&key);
        tr.accepted_remote_reconcile_opens.remove(&key);
    }

    /// Reconciles pending remote reconcile open tickets when `CoreEvent::Error("OpenRemoteThread(h/t)")`
    /// arrives (`C06`): if the front entry had `skip == 0` (the reconcile open itself failed), pop
    /// it to reclaim the orphan ticket; decrement `skip > 0` for remaining entries waiting behind
    /// earlier opens, removing the key once empty.
    pub fn on_remote_open_error(&self, host_id: &str, thread_id: &str) {
        let key = (host_id.to_owned(), thread_id.to_owned());
        let mut tr = self.transient.borrow_mut();
        if tr
            .reopening_active_remote_without_selection
            .as_ref()
            .is_some_and(|(h, t)| h == host_id && t == thread_id)
        {
            tr.reopening_active_remote_without_selection = None;
        }
        let mut failed_ticket = None;
        if let Some(queue) = tr.accepted_remote_reconcile_opens.get_mut(&key) {
            if let Some(&(skip, _)) = queue.front()
                && skip == 0
                && let Some((_, ticket)) = queue.pop_front()
            {
                failed_ticket = Some(ticket);
            }
            for (skip, _) in queue.iter_mut() {
                if *skip > 0 {
                    *skip -= 1;
                }
            }
            if queue.is_empty() {
                tr.accepted_remote_reconcile_opens.remove(&key);
            }
        }
        if let Some(ticket) = failed_ticket {
            tr.manual_reconcile_tickets.remove(&ticket);
        }
    }

    /// Arms a local-select reconcile ticket when `SelectThread` / `SelectThreadAtSeq` is accepted
    /// by Core while `thread_id` has uncertain local interactions (`C06`).
    pub fn record_accepted_local_select_reconcile_if_uncertain(&self, thread_id: &str) {
        let mut tr = self.transient.borrow_mut();
        let has_uncertain = tr
            .uncertain_accepted_interactions
            .keys()
            .any(|k| k.host_id.is_none() && k.thread_id == thread_id);
        if has_uncertain {
            tr.reconcile_ticket_seq = tr.reconcile_ticket_seq.saturating_add(1);
            let ticket = tr.reconcile_ticket_seq;
            tr.accepted_local_select_reconcile_tickets
                .insert(thread_id.to_owned(), ticket);
        }
    }

    /// Consumes an armed local-select reconcile ticket for `thread_id` (`C06`).
    pub fn take_local_select_reconcile_ticket(&self, thread_id: &str) -> Option<u64> {
        self.transient
            .borrow_mut()
            .accepted_local_select_reconcile_tickets
            .remove(thread_id)
    }

    /// Returns deduplicated local thread IDs that still have uncertain accepted interactions but
    /// are NOT currently present in `self.model.threads` or `viewing_archived_thread` (`C06`).
    pub fn unconfirmed_local_uncertain_thread_ids_missing_from_model(&self) -> Vec<String> {
        let local_uncertain_tids: BTreeSet<String> = self
            .transient
            .borrow()
            .uncertain_accepted_interactions
            .keys()
            .filter(|k| k.host_id.is_none())
            .map(|k| k.thread_id.clone())
            .collect();
        if local_uncertain_tids.is_empty() {
            return Vec::new();
        }
        let model = self.model.borrow();
        local_uncertain_tids
            .into_iter()
            .filter(|tid| {
                !model.threads.iter().any(|t| t.id == *tid)
                    && model
                        .viewing_archived_thread
                        .as_ref()
                        .is_none_or(|t| t.id != *tid)
            })
            .collect()
    }

    /// Marks `(key, attempt_seq)` as confirmed accepted by Core (`Ok(Queued | Coalesced)`) (`B03`, `E06`).
    pub fn mark_interaction_attempt_accepted(&self, key: SharedInteractionKey, attempt_seq: u64) {
        let mut tr = self.transient.borrow_mut();
        if matches!(
            tr.shared_interaction_submissions.get(&key),
            Some(SharedSubmissionState::InFlight)
        ) && tr.shared_interaction_attempt_tokens.get(&key).copied() == Some(attempt_seq)
        {
            let remote_target = key.host_id.clone().map(|h| (h, key.thread_id.clone()));
            let newly_accepted = tr
                .accepted_interaction_attempts
                .insert(key, attempt_seq)
                .is_none();
            if newly_accepted && let Some(rt) = remote_target {
                let entry = tr
                    .remote_unsettled_write_counts
                    .entry(rt.clone())
                    .or_insert(0);
                *entry = entry.saturating_add(1);
                tr.reconcile_remote_write_counters_for(&rt.0, &rt.1);
            }
        }
    }

    /// Returns `true` strictly when `key` is currently `InFlight` with the exact `attempt_seq` (`B03`).
    pub fn is_interaction_attempt_active(
        &self,
        key: &SharedInteractionKey,
        attempt_seq: u64,
    ) -> bool {
        let tr = self.transient.borrow();
        matches!(
            tr.shared_interaction_submissions.get(key),
            Some(SharedSubmissionState::InFlight)
        ) && tr.shared_interaction_attempt_tokens.get(key).copied() == Some(attempt_seq)
    }

    /// Returns `true` when `key` is `InFlight` and still queued in `queued_approval_attempts`
    /// without yet having been accepted by Core (`B03` / `B04`).
    pub fn is_approval_queued_unaccepted(&self, key: &SharedInteractionKey) -> bool {
        let tr = self.transient.borrow();
        matches!(
            tr.shared_interaction_submissions.get(key),
            Some(SharedSubmissionState::InFlight)
        ) && !tr.accepted_interaction_attempts.contains_key(key)
            && tr.queued_approval_attempts.iter().any(|(k, _)| k == key)
    }

    /// Peeks the oldest queued `attempt_seq` recorded for `key` without removing it (`B03`).
    pub fn peek_queued_approval_attempt(&self, key: &SharedInteractionKey) -> Option<u64> {
        self.transient
            .borrow()
            .queued_approval_attempts
            .iter()
            .find(|(k, _)| k == key)
            .map(|(_, token)| *token)
    }

    /// Returns the active `attempt_seq` token for `key` if currently `InFlight` (`P1-1`).
    pub fn interaction_submission_attempt_token(&self, key: &SharedInteractionKey) -> Option<u64> {
        self.transient
            .borrow()
            .shared_interaction_attempt_tokens
            .get(key)
            .copied()
    }

    /// Transitions `key` to `Failed(reason)` ONLY when the active lock still carries
    /// `expected_attempt` (`P1-1`: prevents stale queue cancellation from clobbering newer attempts).
    pub fn fail_interaction_submission_if_attempt(
        &self,
        key: &SharedInteractionKey,
        expected_attempt: u64,
        reason: String,
    ) -> bool {
        let mut tr = self.transient.borrow_mut();
        if matches!(
            tr.shared_interaction_submissions.get(key),
            Some(SharedSubmissionState::InFlight)
        ) && tr.shared_interaction_attempt_tokens.get(key).copied() == Some(expected_attempt)
        {
            tr.shared_interaction_attempt_tokens.remove(key);
            tr.accepted_interaction_attempts.remove(key);
            tr.uncertain_accepted_interactions.remove(key);
            tr.protected_remote_writes.remove(key);
            tr.shared_interaction_kinds.remove(key);
            tr.queued_approval_attempts
                .retain(|(k, tok)| !(k == key && *tok == expected_attempt));
            tr.shared_interaction_submissions
                .insert(key.clone(), SharedSubmissionState::Failed(reason));
            if let Some(ref h) = key.host_id {
                tr.reconcile_remote_write_counters_for(h, &key.thread_id);
            }
            true
        } else {
            false
        }
    }

    /// Records a backpressured approval/question command's `(key, attempt_seq)` in FIFO order (`P1-1`, `C05`).
    pub fn record_queued_approval_attempt(&self, key: SharedInteractionKey, attempt_seq: u64) {
        self.transient
            .borrow_mut()
            .queued_approval_attempts
            .push_back((key, attempt_seq));
    }

    /// Pops the oldest queued `attempt_seq` recorded for `key` (`P1-1`).
    pub fn take_queued_approval_attempt(&self, key: &SharedInteractionKey) -> Option<u64> {
        let mut tr = self.transient.borrow_mut();
        let pos = tr
            .queued_approval_attempts
            .iter()
            .position(|(k, _)| k == key)?;
        tr.queued_approval_attempts
            .remove(pos)
            .map(|(_, token)| token)
    }

    /// Transitions `key` to `Failed(reason)` so the user can explicitly retry (`P1-07`).
    pub fn fail_interaction_submission(&self, key: &SharedInteractionKey, reason: String) -> bool {
        let mut tr = self.transient.borrow_mut();
        if matches!(
            tr.shared_interaction_submissions.get(key),
            Some(SharedSubmissionState::InFlight)
        ) {
            tr.shared_interaction_attempt_tokens.remove(key);
            tr.accepted_interaction_attempts.remove(key);
            tr.uncertain_accepted_interactions.remove(key);
            tr.protected_remote_writes.remove(key);
            tr.shared_interaction_kinds.remove(key);
            tr.queued_approval_attempts.retain(|(k, _)| k != key);
            tr.shared_interaction_submissions
                .insert(key.clone(), SharedSubmissionState::Failed(reason));
            if let Some(ref h) = key.host_id {
                tr.reconcile_remote_write_counters_for(h, &key.thread_id);
            }
            true
        } else {
            false
        }
    }

    /// Removes `key` from the shared interaction submission lock table (`P1-07`).
    pub fn clear_interaction_submission(&self, key: &SharedInteractionKey) -> bool {
        let mut tr = self.transient.borrow_mut();
        tr.shared_interaction_attempt_tokens.remove(key);
        tr.accepted_interaction_attempts.remove(key);
        tr.uncertain_accepted_interactions.remove(key);
        tr.protected_remote_writes.remove(key);
        tr.shared_interaction_kinds.remove(key);
        tr.queued_approval_attempts.retain(|(k, _)| k != key);
        let removed = tr.shared_interaction_submissions.remove(key).is_some();
        if let Some(ref h) = key.host_id {
            tr.reconcile_remote_write_counters_for(h, &key.thread_id);
        }
        removed
    }

    /// Marks all currently Core-accepted interaction attempts as outcome-uncertain with a fresh
    /// monotonic `lag_ticket` (e.g. on `Lagged`) so ONLY confirmed post-`Lagged` authoritative
    /// replies covering each specific target can unlock them (`B05`, `C06`).
    pub fn mark_accepted_interactions_uncertain(&self) -> Option<u64> {
        let mut tr = self.transient.borrow_mut();
        let keys: Vec<SharedInteractionKey> =
            tr.accepted_interaction_attempts.keys().cloned().collect();
        if keys.is_empty() {
            tr.pending_lag_reconcile_ticket = None;
            tr.pending_lag_hydrate_reconcile_ticket = None;
            tr.pending_lag_active_reload_ticket = None;
            return None;
        }
        tr.reconcile_ticket_seq = tr.reconcile_ticket_seq.saturating_add(1);
        let lag_ticket = tr.reconcile_ticket_seq;
        for key in keys {
            if key.host_id.is_some() {
                tr.protected_remote_writes
                    .insert(key.clone(), ProtectedRemoteWriteOrigin::PreLagUnobservedRpc);
            }
            tr.uncertain_accepted_interactions.insert(key, lag_ticket);
        }
        // E06 + G04 + I03 + I04: wire-write counters cannot be relied upon after `Lagged`, while
        // remote accepted writes recorded in `protected_remote_writes` remain protected from
        // premature auto-unlock on recovery reopen snapshots (only disappearance, real result, or
        // explicit manual refresh unlocks them).
        tr.remote_unsettled_write_counts.clear();
        tr.remote_unattributed_error_counts.clear();
        tr.deferred_wire_reconcile_snapshots.clear();
        tr.pending_lag_reconcile_ticket = Some(lag_ticket);
        tr.pending_lag_hydrate_reconcile_ticket = Some(lag_ticket);
        tr.pending_lag_active_reload_ticket = Some(lag_ticket);
        Some(lag_ticket)
    }

    /// Fails all Core-accepted in-flight interactions when the event subscription channel closes (`B05`, `C05`, `H09`).
    pub fn fail_all_accepted_interactions_on_channel_closed(&self, reason: &str) -> usize {
        let mut tr = self.transient.borrow_mut();
        let keys: Vec<SharedInteractionKey> =
            tr.accepted_interaction_attempts.keys().cloned().collect();
        let mut changed = 0usize;
        for key in keys {
            tr.accepted_interaction_attempts.remove(&key);
            tr.uncertain_accepted_interactions.remove(&key);
            tr.protected_remote_writes.remove(&key);
            tr.shared_interaction_attempt_tokens.remove(&key);
            let kind = tr.shared_interaction_kinds.remove(&key);
            if matches!(
                tr.shared_interaction_submissions.get(&key),
                Some(SharedSubmissionState::InFlight)
            ) {
                let effective_reason = match kind {
                    Some(SharedInteractionKind::Question) => {
                        "事件订阅通道已关闭，已受理问答提交结果未知，请重连核对后再操作".to_owned()
                    }
                    _ => reason.to_owned(),
                };
                tr.shared_interaction_submissions
                    .insert(key, SharedSubmissionState::Failed(effective_reason));
                changed += 1;
            }
        }
        tr.pending_lag_reconcile_ticket = None;
        tr.pending_lag_hydrate_reconcile_ticket = None;
        tr.pending_lag_active_reload_ticket = None;
        tr.accepted_solicited_hydrate_tickets.clear();
        tr.queued_solicited_hydrate_tickets.clear();
        tr.accepted_solicited_hydrate_permits.clear();
        tr.queued_solicited_hydrate_permits.clear();
        tr.current_frame_matched_hydrate_permit = None;
        tr.current_frame_hydrate_classified_by_pump = false;
        tr.current_frame_hydrate_confirmed_absent_ids.clear();
        tr.current_frame_hydrate_followup_ids = None;
        tr.current_frame_hydrate_error_classified_by_pump = None;
        tr.current_frame_partial_recovery_hydrate = false;
        tr.current_frame_recovery_absent_ids.clear();
        tr.current_frame_recovery_unconfirmed_exit = false;
        tr.last_initial_state_page0_local_ids.clear();
        tr.protected_remote_writes.clear();
        tr.manual_reconcile_tickets.clear();
        tr.unobserved_remote_rpc_attempts.clear();
        tr.reopening_active_remote_without_selection = None;
        tr.accepted_remote_reconcile_opens.clear();
        tr.queued_remote_reconcile_opens.clear();
        tr.deferred_remote_reconcile_tickets.clear();
        tr.remote_unsettled_write_counts.clear();
        tr.remote_unattributed_error_counts.clear();
        tr.deferred_wire_reconcile_snapshots.clear();
        tr.accepted_local_select_reconcile_tickets.clear();
        changed
    }

    /// Target-scoped, ticket-freshness-checked reconciliation for LOCAL threads ONLY (`C06`).
    ///
    /// - Only inspects Core-accepted local keys (`host_id == None`) whose `thread_id` is in `thread_ids`.
    /// - Never touches remote (`host_id.is_some()`) or uncovered local keys.
    /// - If `interaction_id` is absent from the thread's `pending_interactions` -> clears lock.
    /// - If `interaction_id` is STILL pending -> transitions to `Failed` STRICTLY when the key is
    ///   marked uncertain with `marked_ticket` AND `confirmed_ticket >= Some(marked_ticket)`.
    pub fn reconcile_local_threads_interactions(
        &self,
        thread_ids: &[String],
        confirmed_ticket: Option<u64>,
    ) -> usize {
        if thread_ids.is_empty() {
            return 0;
        }
        let tracked: Vec<(SharedInteractionKey, Option<u64>)> = {
            let tr = self.transient.borrow();
            tr.accepted_interaction_attempts
                .keys()
                .filter(|k| k.host_id.is_none() && thread_ids.iter().any(|tid| tid == &k.thread_id))
                .map(|k| {
                    (
                        k.clone(),
                        tr.uncertain_accepted_interactions.get(k).copied(),
                    )
                })
                .collect()
        };
        if tracked.is_empty() {
            return 0;
        }
        let mut to_clear = Vec::new();
        let mut to_fail = Vec::new();
        {
            let model = self.model.borrow();
            for (key, marked_ticket) in tracked {
                let local_thread = model
                    .threads
                    .iter()
                    .find(|t| t.id == key.thread_id)
                    .or_else(|| {
                        model
                            .viewing_archived_thread
                            .as_ref()
                            .filter(|t| t.id == key.thread_id)
                    });
                if let Some(thread) = local_thread {
                    let still_pending = thread
                        .pending_interactions
                        .iter()
                        .any(|p| p.id == key.interaction_id);
                    if !still_pending {
                        to_clear.push(key);
                    } else if let (Some(marked), Some(confirmed)) =
                        (marked_ticket, confirmed_ticket)
                        && confirmed >= marked
                    {
                        to_fail.push(key);
                    }
                }
            }
        }
        self.apply_interaction_reconcile_decisions(to_clear, to_fail)
    }

    /// Target-scoped, ticket-freshness-checked reconciliation for ONE remote thread against an
    /// explicit authoritative `pending_interactions` slice (works both when focused and when
    /// running in the background while another thread has focus, `C06`).
    pub fn reconcile_remote_thread_interactions_with_pending(
        &self,
        host_id: &str,
        shared_workspace_id: Option<&str>,
        thread_id: &str,
        authoritative_pending: &[PendingInteractionRef],
        confirmed_ticket: Option<u64>,
    ) -> usize {
        const MAX_AUTHORITATIVE_REMOTE_PENDING_CACHE: usize = 64;
        let tracked: Vec<(SharedInteractionKey, Option<u64>)> = {
            let mut tr = self.transient.borrow_mut();
            let cache_key = (host_id.to_owned(), thread_id.to_owned());
            if !tr
                .last_authoritative_remote_pending
                .contains_key(&cache_key)
            {
                while tr.last_authoritative_remote_pending.len()
                    >= MAX_AUTHORITATIVE_REMOTE_PENDING_CACHE
                {
                    if let Some(oldest) = tr.last_authoritative_remote_pending_order.pop_front() {
                        tr.last_authoritative_remote_pending.remove(&oldest);
                    } else {
                        break;
                    }
                }
                tr.last_authoritative_remote_pending_order
                    .push_back(cache_key.clone());
            }
            tr.last_authoritative_remote_pending.insert(
                cache_key,
                (
                    shared_workspace_id.map(str::to_owned),
                    authoritative_pending.to_vec(),
                ),
            );
            let distinct_ws: BTreeSet<&str> = if shared_workspace_id.is_none() {
                tr.accepted_interaction_attempts
                    .keys()
                    .filter(|k| k.host_id.as_deref() == Some(host_id) && k.thread_id == thread_id)
                    .filter_map(|k| k.shared_workspace_id.as_deref())
                    .collect()
            } else {
                BTreeSet::new()
            };
            let ambiguous_multi_ws = shared_workspace_id.is_none() && distinct_ws.len() > 1;
            tr.accepted_interaction_attempts
                .keys()
                .filter(|k| {
                    k.host_id.as_deref() == Some(host_id)
                        && k.thread_id == thread_id
                        && match (shared_workspace_id, k.shared_workspace_id.as_deref()) {
                            (Some(sw), Some(ksw)) => sw == ksw,
                            (None, Some(_)) if ambiguous_multi_ws => false,
                            _ => true,
                        }
                })
                .map(|k| {
                    (
                        k.clone(),
                        tr.uncertain_accepted_interactions.get(k).copied(),
                    )
                })
                .collect()
        };
        if tracked.is_empty() {
            // H12 + L09: purge stale deferred snapshots, orphan reconcile open tickets, and any
            // consumed manual reconcile ticket when no accepted interactions remain on `(host_id, thread_id)`.
            let rt_key = (host_id.to_owned(), thread_id.to_owned());
            let mut tr = self.transient.borrow_mut();
            if let Some(t) = confirmed_ticket {
                tr.manual_reconcile_tickets.remove(&t);
            }
            tr.deferred_wire_reconcile_snapshots.remove(&rt_key);
            let has_any_tracked = tr
                .accepted_interaction_attempts
                .keys()
                .any(|k| k.host_id.as_deref() == Some(host_id) && k.thread_id == thread_id);
            if !has_any_tracked
                && let Some(removed_q) = tr.accepted_remote_reconcile_opens.remove(&rt_key)
            {
                for (_, orphan_t) in removed_q {
                    tr.manual_reconcile_tickets.remove(&orphan_t);
                }
            }
            return 0;
        }
        let mut to_clear = Vec::new();
        let mut still_pending_tracked = Vec::new();
        for (key, marked_ticket) in tracked {
            let still_pending = authoritative_pending
                .iter()
                .any(|p| p.id == key.interaction_id);
            if !still_pending {
                to_clear.push(key);
            } else {
                still_pending_tracked.push((key, marked_ticket));
            }
        }
        // E06 + G04 + I03 + I04: Pass 1 deducts cleared interactions from
        // `remote_unsettled_write_counts`; Pass 2 NEVER unlocks still-pending protected remote
        // writes on non-manual snapshots (`!is_manual_ticket`). On explicit manual refresh
        // (`is_manual_ticket == true`), `AbsorbedAmbiguousError` (or `remaining_in_flight == 0`)
        // unlocks cleanly to `Failed` so the user can retry and queued successors advance.
        let (remaining_in_flight, is_manual_ticket, protected_origins) = {
            let rt_key = (host_id.to_owned(), thread_id.to_owned());
            let mut tr = self.transient.borrow_mut();
            if !to_clear.is_empty()
                && let Some(cnt) = tr.remote_unsettled_write_counts.get_mut(&rt_key)
            {
                *cnt = cnt.saturating_sub(to_clear.len());
                if *cnt == 0 {
                    tr.remote_unsettled_write_counts.remove(&rt_key);
                }
            }
            let rem = tr
                .remote_unsettled_write_counts
                .get(&rt_key)
                .copied()
                .unwrap_or(0);
            let is_manual =
                confirmed_ticket.is_some_and(|t| tr.manual_reconcile_tickets.remove(&t));
            let origins: Vec<Option<ProtectedRemoteWriteOrigin>> = still_pending_tracked
                .iter()
                .map(|(k, _)| tr.protected_remote_writes.get(k).copied())
                .collect();
            (rem, is_manual, origins)
        };
        let mut to_fail = Vec::new();
        let mut blocked_by_in_flight = false;
        for ((key, marked_ticket), protected_origin) in still_pending_tracked
            .into_iter()
            .zip(protected_origins.into_iter())
        {
            let ticket_ready = matches!(
                (marked_ticket, confirmed_ticket),
                (Some(marked), Some(confirmed)) if confirmed >= marked
            );
            if protected_origin.is_some() && !is_manual_ticket {
                // G04 + I03 + I04: auto recovery reopen snapshot CANNOT distinguish a dropped
                // error from an async remote write still flying on the wire — keep `InFlight + uncertain`!
                continue;
            }
            let manual_absorbed_ready = is_manual_ticket
                && protected_origin == Some(ProtectedRemoteWriteOrigin::AbsorbedAmbiguousError);
            if (remaining_in_flight == 0 || manual_absorbed_ready) && ticket_ready {
                to_fail.push(key);
            } else if remaining_in_flight > 0 && ticket_ready {
                blocked_by_in_flight = true;
            }
        }
        if blocked_by_in_flight && let Some(ticket) = confirmed_ticket {
            self.preserve_remote_reconcile_open_ticket(
                host_id.to_owned(),
                thread_id.to_owned(),
                ticket,
            );
            self.transient
                .borrow_mut()
                .deferred_wire_reconcile_snapshots
                .insert(
                    (host_id.to_owned(), thread_id.to_owned()),
                    (
                        shared_workspace_id.map(str::to_owned),
                        authoritative_pending.to_vec(),
                        ticket,
                    ),
                );
        } else if confirmed_ticket.is_some() {
            self.transient
                .borrow_mut()
                .deferred_wire_reconcile_snapshots
                .remove(&(host_id.to_owned(), thread_id.to_owned()));
        }
        let changed = self.apply_interaction_reconcile_decisions(to_clear, to_fail);
        if changed > 0 {
            self.transient
                .borrow_mut()
                .reconcile_remote_write_counters_for(host_id, thread_id);
        }
        changed
    }

    /// Target-scoped, ticket-freshness-checked reconciliation for ONE remote thread (`C06`).
    ///
    /// Prefers the matching `self.model.active_remote_thread` authoritative pending list, and
    /// falls back to `last_authoritative_remote_pending` when the remote thread was opened in the
    /// background while another session held focus.
    pub fn reconcile_remote_thread_interactions(
        &self,
        host_id: &str,
        shared_workspace_id: Option<&str>,
        thread_id: &str,
        confirmed_ticket: Option<u64>,
    ) -> usize {
        let active_snapshot: Option<(Option<String>, Vec<PendingInteractionRef>)> = {
            let model = self.model.borrow();
            model
                .active_remote_thread
                .as_ref()
                .filter(|v| {
                    v.host_id == host_id
                        && v.summary.thread_id == thread_id
                        && shared_workspace_id.is_none_or(|sw| {
                            v.shared_workspace_id.is_empty() || v.shared_workspace_id == sw
                        })
                })
                .map(|v| {
                    (
                        (!v.shared_workspace_id.is_empty()).then(|| v.shared_workspace_id.clone()),
                        v.thread.pending_interactions.clone(),
                    )
                })
        };
        let resolved = active_snapshot.or_else(|| {
            let tr = self.transient.borrow();
            tr.last_authoritative_remote_pending
                .iter()
                .find(|((h, t), _)| h == host_id && t == thread_id)
                .map(|(_, entry)| entry.clone())
        });
        let Some((cached_sw, pending)) = resolved else {
            return 0;
        };
        let effective_sw = shared_workspace_id.or(cached_sw.as_deref());
        self.reconcile_remote_thread_interactions_with_pending(
            host_id,
            effective_sw,
            thread_id,
            &pending,
            confirmed_ticket,
        )
    }

    fn apply_interaction_reconcile_decisions(
        &self,
        to_clear: Vec<SharedInteractionKey>,
        to_fail: Vec<SharedInteractionKey>,
    ) -> usize {
        if to_clear.is_empty() && to_fail.is_empty() {
            return 0;
        }
        let mut changed = 0usize;
        let mut touched_remotes: BTreeSet<(String, String)> = BTreeSet::new();
        let mut failed_remote_counts: HashMap<(String, String), usize> = HashMap::new();
        let mut tr = self.transient.borrow_mut();
        for key in to_clear {
            let remote_target = key.host_id.clone().map(|h| (h, key.thread_id.clone()));
            if let Some(ref rt) = remote_target {
                touched_remotes.insert(rt.clone());
            }
            let _protected_origin = tr.protected_remote_writes.remove(&key);
            let was_accepted_remote =
                tr.accepted_interaction_attempts.remove(&key).is_some() && key.host_id.is_some();
            let attempt_token = tr
                .shared_interaction_attempt_tokens
                .remove(&key)
                .unwrap_or(0);
            tr.uncertain_accepted_interactions.remove(&key);
            tr.shared_interaction_kinds.remove(&key);
            if tr.shared_interaction_submissions.remove(&key).is_some() {
                // M05 + K03 + K04: ANY Core-accepted remote write cleared via snapshot
                // reconciliation (`Reconnected`, `RemoteThreadOpened`, etc.) before its own local
                // RPC worker emits a terminal event may still deliver 1 late terminal event —
                // record `(interaction_id, attempt_token)` unconditionally regardless of
                // `protected_origin` so successors (`Q`) are shielded!
                if was_accepted_remote && let Some((h, t)) = remote_target {
                    tr.record_unobserved_remote_rpc_attempt(
                        h,
                        t,
                        key.interaction_id,
                        attempt_token,
                    );
                }
                changed += 1;
            }
        }
        for key in to_fail {
            let remote_target = key.host_id.clone().map(|h| (h, key.thread_id.clone()));
            if let Some(ref rt) = remote_target {
                touched_remotes.insert(rt.clone());
            }
            let protected_origin = tr.protected_remote_writes.remove(&key);
            let was_accepted_remote =
                tr.accepted_interaction_attempts.remove(&key).is_some() && key.host_id.is_some();
            let attempt_token = tr
                .shared_interaction_attempt_tokens
                .remove(&key)
                .unwrap_or(0);
            tr.uncertain_accepted_interactions.remove(&key);
            tr.shared_interaction_kinds.remove(&key);
            if matches!(
                tr.shared_interaction_submissions.get(&key),
                Some(SharedSubmissionState::InFlight)
            ) {
                let key_id = key.interaction_id.clone();
                tr.shared_interaction_submissions.insert(
                    key,
                    SharedSubmissionState::Failed(
                        "状态核对后确认该交互仍待处理，请手动重新提交".to_owned(),
                    ),
                );
                if let Some((h, t)) = remote_target {
                    *failed_remote_counts
                        .entry((h.clone(), t.clone()))
                        .or_insert(0) += 1;
                    // I04 + K03 + K04 + M06: BOTH `PreLagUnobservedRpc` (e.g. A) AND
                    // `AbsorbedAmbiguousError` (e.g. Q manually released before its own RPC
                    // terminal event returned) may still emit 1 late ID-less error — record exact
                    // `(interaction_id, attempt_token)`!
                    if was_accepted_remote && protected_origin.is_some() {
                        tr.record_unobserved_remote_rpc_attempt(h, t, key_id, attempt_token);
                    }
                }
                changed += 1;
            }
        }
        for (rt_key, failed_n) in failed_remote_counts {
            if let Some(cnt) = tr.remote_unattributed_error_counts.get_mut(&rt_key) {
                *cnt = cnt.saturating_sub(failed_n);
                if *cnt == 0 {
                    tr.remote_unattributed_error_counts.remove(&rt_key);
                }
            }
        }
        for (h, t) in touched_remotes {
            tr.reconcile_remote_write_counters_for(&h, &t);
        }
        changed
    }

    /// Legacy compatibility helper: reconciles only already-disappeared local interactions without
    /// ever unlocking uncertain entries without an explicit freshness ticket (`C06`).
    pub fn reconcile_accepted_interactions_from_model(&self) -> usize {
        let local_ids: Vec<String> = self
            .model
            .borrow()
            .threads
            .iter()
            .map(|t| t.id.clone())
            .collect();
        self.reconcile_local_threads_interactions(&local_ids, None)
    }

    /// Returns `true` when `key` currently has an in-flight submission (`P1-07`).
    pub fn is_interaction_submitting(&self, key: &SharedInteractionKey) -> bool {
        matches!(
            self.transient
                .borrow()
                .shared_interaction_submissions
                .get(key),
            Some(SharedSubmissionState::InFlight)
        )
    }

    /// Returns the current [`SharedSubmissionState`] for `key`, if any (`P1-07`).
    pub fn interaction_submission_state(
        &self,
        key: &SharedInteractionKey,
    ) -> Option<SharedSubmissionState> {
        self.transient
            .borrow()
            .shared_interaction_submissions
            .get(key)
            .cloned()
    }

    /// Records a monotonic `UiIntent::ResolveApproval` dispatch receipt (`P1-07`).
    pub fn record_approval_dispatch_receipt(
        &self,
        key: SharedInteractionKey,
        outcome: ApprovalDispatchOutcome,
    ) -> ApprovalDispatchReceipt {
        let mut tr = self.transient.borrow_mut();
        tr.approval_dispatch_seq = tr.approval_dispatch_seq.saturating_add(1);
        let receipt = ApprovalDispatchReceipt {
            seq: tr.approval_dispatch_seq,
            key,
            outcome,
        };
        tr.last_approval_dispatch_receipt = Some(receipt.clone());
        receipt
    }

    /// Clears all shared submission lock entries matching a resolved interaction receipt (`P1-07`).
    pub fn clear_interaction_submissions_matching(
        &self,
        host_id: Option<&str>,
        shared_workspace_id: Option<&str>,
        thread_id: &str,
        interaction_id: &str,
    ) -> usize {
        self.clear_interaction_submissions_matching_detailed(
            host_id,
            shared_workspace_id,
            thread_id,
            interaction_id,
        )
        .0
    }

    fn clear_interaction_submissions_matching_detailed(
        &self,
        host_id: Option<&str>,
        shared_workspace_id: Option<&str>,
        thread_id: &str,
        interaction_id: &str,
    ) -> (usize, usize) {
        let mut tr = self.transient.borrow_mut();
        let base_matches: Vec<SharedInteractionKey> = tr
            .shared_interaction_submissions
            .keys()
            .filter(|k| {
                k.host_id.as_deref() == host_id
                    && k.thread_id == thread_id
                    && k.interaction_id == interaction_id
            })
            .cloned()
            .collect();
        let target_keys: Vec<SharedInteractionKey> = match shared_workspace_id {
            Some(sw) => base_matches
                .into_iter()
                .filter(|k| k.shared_workspace_id.as_deref() == Some(sw))
                .collect(),
            None if host_id.is_none() => base_matches
                .into_iter()
                .filter(|k| k.shared_workspace_id.is_none())
                .collect(),
            None => {
                let none_ws: Vec<SharedInteractionKey> = base_matches
                    .iter()
                    .filter(|k| k.shared_workspace_id.is_none())
                    .cloned()
                    .collect();
                if !none_ws.is_empty() {
                    none_ws
                } else if base_matches.len() == 1 {
                    base_matches
                } else {
                    Vec::new()
                }
            }
        };
        let mut removed = 0usize;
        let mut removed_accepted_remote = 0usize;
        for key in target_keys {
            tr.shared_interaction_attempt_tokens.remove(&key);
            if tr.accepted_interaction_attempts.remove(&key).is_some() && key.host_id.is_some() {
                removed_accepted_remote += 1;
            }
            tr.uncertain_accepted_interactions.remove(&key);
            tr.protected_remote_writes.remove(&key);
            tr.shared_interaction_kinds.remove(&key);
            tr.queued_approval_attempts.retain(|(k, _)| k != &key);
            if tr.shared_interaction_submissions.remove(&key).is_some() {
                removed += 1;
            }
        }
        if let Some(hid) = host_id
            && removed_accepted_remote > 0
        {
            let rt_key = (hid.to_owned(), thread_id.to_owned());
            if let Some(cnt) = tr.remote_unsettled_write_counts.get_mut(&rt_key) {
                *cnt = cnt.saturating_sub(removed_accepted_remote);
                if *cnt == 0 {
                    tr.remote_unsettled_write_counts.remove(&rt_key);
                }
            }
            tr.reconcile_remote_write_counters_for(hid, thread_id);
            // E06: once unsettled wire writes hit `0`, complete any deferred authoritative
            // `RemoteThreadOpened` snapshot unlock (never unlocking without a confirmed snapshot!).
            removed += tr.apply_deferred_wire_reconcile_snapshot_if_settled(
                hid,
                thread_id,
                "同会话其余远端交互已结算，权威快照确认该交互仍待处理，请重试",
            );
        }
        (removed, removed_accepted_remote)
    }

    /// Single-writer remote resolution settlement called exclusively by `bridge::reducer` on
    /// `CoreEvent::RemoteInteractionResolved` (`K03`, `M06`): enforces strict 1:1 network
    /// responsibility conservation (`Delta(U + I) = -1`):
    /// - Clears matching business locks and counts `removed_accepted_remote`.
    /// - STRICTLY when `removed_accepted_remote == 0`, pops the earliest single matching
    ///   `(id == interaction_id, _)` entry from `unobserved_remote_rpc_attempts[(H, T)]`.
    /// - When `removed_accepted_remote > 0` (e.g. retry `A2` is active while `A1` sits in
    ///   `unobserved_remote_rpc_attempts`), retiring `A2` already satisfies this event's 1 unit
    ///   of network responsibility — `A1`'s protection stays intact!
    pub fn settle_remote_interaction_resolved(
        &self,
        host_id: &str,
        shared_workspace_id: Option<&str>,
        thread_id: &str,
        interaction_id: &str,
    ) -> bool {
        let (removed_locks, removed_accepted_remote) = self
            .clear_interaction_submissions_matching_detailed(
                Some(host_id),
                shared_workspace_id,
                thread_id,
                interaction_id,
            );
        let retired_unobserved = if removed_accepted_remote == 0 {
            self.acknowledge_remote_interaction_rpc_resolved(host_id, thread_id, interaction_id)
        } else {
            false
        };
        removed_locks > 0 || retired_unobserved
    }

    /// Single-writer RPC terminal acknowledgment (`K03`, `M06`): retires the earliest matching
    /// `(id == interaction_id, _)` entry from `unobserved_remote_rpc_attempts[(host_id, thread_id)]`
    /// so an unrelated success (or repeated observer cleanup) NEVER consumes another RPC's protection.
    pub fn acknowledge_remote_interaction_rpc_resolved(
        &self,
        host_id: &str,
        thread_id: &str,
        interaction_id: &str,
    ) -> bool {
        let rt_key = (host_id.to_owned(), thread_id.to_owned());
        let mut tr = self.transient.borrow_mut();
        let mut removed = false;
        let mut empty_after = false;
        if let Some(queue) = tr.unobserved_remote_rpc_attempts.get_mut(&rt_key)
            && let Some(pos) = queue.iter().position(|(id, _)| id == interaction_id)
        {
            queue.remove(pos);
            removed = true;
            empty_after = queue.is_empty();
        }
        if empty_after {
            tr.unobserved_remote_rpc_attempts.remove(&rt_key);
        }
        removed
    }

    /// Detailed attribution for Core interaction errors (`C04`, `C05`, `C06`):
    /// - Local approvals (`ResolveApproval*`) filter `host_id == None && kind == Approval`.
    /// - Local questions (`ResolveQuestion*` / `CancelQuestion`) filter `host_id == None && kind == Question`.
    /// - Remote interactions (`ResolveRemoteInteraction(host/tid)`) filter ALL accepted in-flight
    ///   submissions (BOTH `Approval` AND `Question`!) for `(host, tid)`.
    /// - Uniquely-identifiable single accepted candidate -> `Failed(message)`.
    /// - Multiple accepted candidates -> stamps every candidate in `uncertain_accepted_interactions`
    ///   with a fresh monotonic `ticket` and returns exact local/remote targets to reconcile.
    pub fn fail_or_mark_ambiguous_interaction_submissions_on_core_error_detailed(
        &self,
        base_op: &str,
        target_arg: Option<&str>,
        message: &str,
    ) -> InteractionErrorAttribution {
        let mut tr = self.transient.borrow_mut();
        let candidates: Vec<SharedInteractionKey> = match base_op {
            "ResolveApproval" | "ResolveApprovalForSession" => tr
                .accepted_interaction_attempts
                .keys()
                .filter(|k| {
                    k.host_id.is_none()
                        && tr
                            .shared_interaction_kinds
                            .get(*k)
                            .copied()
                            .unwrap_or(SharedInteractionKind::Approval)
                            == SharedInteractionKind::Approval
                        && matches!(
                            tr.shared_interaction_submissions.get(*k),
                            Some(SharedSubmissionState::InFlight)
                        )
                })
                .cloned()
                .collect(),
            "ResolveQuestion" | "ResolveMultiQuestion" | "CancelQuestion" => tr
                .accepted_interaction_attempts
                .keys()
                .filter(|k| {
                    k.host_id.is_none()
                        && tr.shared_interaction_kinds.get(*k).copied()
                            == Some(SharedInteractionKind::Question)
                        && matches!(
                            tr.shared_interaction_submissions.get(*k),
                            Some(SharedSubmissionState::InFlight)
                        )
                })
                .cloned()
                .collect(),
            "ResolveRemoteInteraction" => {
                let Some((err_host, err_tid)) = target_arg
                    .and_then(|arg| arg.split_once('/'))
                    .filter(|(h, t)| !h.trim().is_empty() && !t.trim().is_empty())
                else {
                    return InteractionErrorAttribution::default();
                };
                tr.accepted_interaction_attempts
                    .keys()
                    .filter(|k| {
                        k.host_id.as_deref() == Some(err_host)
                            && k.thread_id == err_tid
                            && matches!(
                                tr.shared_interaction_submissions.get(*k),
                                Some(SharedSubmissionState::InFlight)
                            )
                    })
                    .cloned()
                    .collect()
            }
            _ => Vec::new(),
        };
        let remote_err_key = if base_op == "ResolveRemoteInteraction" {
            target_arg
                .and_then(|arg| arg.split_once('/'))
                .filter(|(h, t)| !h.trim().is_empty() && !t.trim().is_empty())
                .map(|(h, t)| (h.to_owned(), t.to_owned()))
        } else {
            None
        };
        // G04 + I03 + I04 + K03 + K04 + M05 + M06: if any previously accepted remote write was
        // removed via snapshot reconciliation (`to_clear` or `to_fail`) before its local RPC
        // terminal event arrived, pop 1 exact entry from `unobserved_remote_rpc_attempts[(H, T)]`
        // to absorb this late ID-less `ResolveRemoteInteraction` error so it NEVER blindly kills a
        // newly promoted successor (`Q` or `R`), while ALSO decrementing
        // `remote_unsettled_write_counts` so explicit manual card refresh cleanly unlocks the
        // candidate if the error was actually its own (zero deadlock!).
        let popped_unobserved = if let Some(ref rt_key) = remote_err_key {
            let mut popped = false;
            let mut empty_after = false;
            if let Some(queue) = tr.unobserved_remote_rpc_attempts.get_mut(rt_key)
                && queue.pop_front().is_some()
            {
                popped = true;
                empty_after = queue.is_empty();
            }
            if empty_after {
                tr.unobserved_remote_rpc_attempts.remove(rt_key);
            }
            popped
        } else {
            false
        };
        if popped_unobserved && let Some(ref rt_key) = remote_err_key {
            if let Some(cnt) = tr.remote_unsettled_write_counts.get_mut(rt_key) {
                *cnt = cnt.saturating_sub(1);
                if *cnt == 0 {
                    tr.remote_unsettled_write_counts.remove(rt_key);
                }
            }
            if !candidates.is_empty() {
                tr.reconcile_ticket_seq = tr.reconcile_ticket_seq.saturating_add(1);
                let ticket = tr.reconcile_ticket_seq;
                for key in candidates {
                    tr.protected_remote_writes
                        .entry(key.clone())
                        .or_insert(ProtectedRemoteWriteOrigin::AbsorbedAmbiguousError);
                    tr.uncertain_accepted_interactions.insert(key, ticket);
                }
                tr.reconcile_remote_write_counters_for(&rt_key.0, &rt_key.1);
            }
            return InteractionErrorAttribution::default();
        }
        if let Some(ref rt_key) = remote_err_key
            && let Some(cnt) = tr.remote_unsettled_write_counts.get_mut(rt_key)
        {
            *cnt = cnt.saturating_sub(1);
            if *cnt == 0 {
                tr.remote_unsettled_write_counts.remove(rt_key);
            }
        }
        if candidates.len() == 1 {
            let key = &candidates[0];
            tr.shared_interaction_attempt_tokens.remove(key);
            tr.accepted_interaction_attempts.remove(key);
            tr.uncertain_accepted_interactions.remove(key);
            tr.protected_remote_writes.remove(key);
            tr.shared_interaction_kinds.remove(key);
            tr.shared_interaction_submissions.insert(
                key.clone(),
                SharedSubmissionState::Failed(message.to_owned()),
            );
            if let Some(ref rt_key) = remote_err_key {
                tr.reconcile_remote_write_counters_for(&rt_key.0, &rt_key.1);
            }
            InteractionErrorAttribution {
                unlocked: 1,
                ..Default::default()
            }
        } else if candidates.len() > 1 {
            // E06 + P1-1: multi-candidate errors WITHOUT a confirmed authoritative reopen snapshot
            // MUST ALWAYS remain fail-closed (`unlocked == 0`, marked `uncertain`). ONLY when an
            // earlier authoritative `RemoteThreadOpened` snapshot was deferred strictly because
            // `remaining_in_flight > 0`, and this error brings `remaining_in_flight == 0`, finish
            // that deferred snapshot unlock!
            let mut incremented_remote_err = false;
            if let Some(ref rt_key) = remote_err_key
                && tr.deferred_wire_reconcile_snapshots.contains_key(rt_key)
            {
                let err_cnt = tr
                    .remote_unattributed_error_counts
                    .entry(rt_key.clone())
                    .or_insert(0);
                *err_cnt = err_cnt.saturating_add(1);
                incremented_remote_err = true;
                tr.reconcile_remote_write_counters_for(&rt_key.0, &rt_key.1);
                let unlocked = tr.apply_deferred_wire_reconcile_snapshot_if_settled(
                    &rt_key.0, &rt_key.1, message,
                );
                if unlocked > 0 {
                    return InteractionErrorAttribution {
                        unlocked,
                        ..Default::default()
                    };
                }
            }
            tr.reconcile_ticket_seq = tr.reconcile_ticket_seq.saturating_add(1);
            let ticket = tr.reconcile_ticket_seq;
            let mut local_set = BTreeSet::new();
            let mut remote_targets: Vec<(String, Option<String>, String)> = Vec::new();
            for key in candidates {
                if let Some(ref host_id) = key.host_id {
                    let target = (
                        host_id.clone(),
                        key.shared_workspace_id.clone(),
                        key.thread_id.clone(),
                    );
                    if !remote_targets
                        .iter()
                        .any(|(h, _, t)| h == &target.0 && t == &target.2)
                    {
                        remote_targets.push(target);
                    }
                } else {
                    local_set.insert(key.thread_id.clone());
                }
                tr.uncertain_accepted_interactions.insert(key, ticket);
            }
            if let Some(ref rt_key) = remote_err_key {
                if !incremented_remote_err {
                    let err_cnt = tr
                        .remote_unattributed_error_counts
                        .entry(rt_key.clone())
                        .or_insert(0);
                    *err_cnt = err_cnt.saturating_add(1);
                }
                tr.reconcile_remote_write_counters_for(&rt_key.0, &rt_key.1);
            }
            InteractionErrorAttribution {
                unlocked: 0,
                ambiguous_ticket: Some(ticket),
                local_thread_ids: local_set.into_iter().collect(),
                remote_targets,
            }
        } else {
            InteractionErrorAttribution::default()
        }
    }

    /// Unlocks a uniquely-identifiable Core-accepted in-flight shared submission upon
    /// `CoreEvent::Error`, or marks ambiguous multi-candidate accepted submissions uncertain for
    /// authoritative snapshot reconciliation (`B03`, `C05`).
    pub fn fail_or_mark_ambiguous_interaction_submissions_on_core_error(
        &self,
        base_op: &str,
        target_arg: Option<&str>,
        message: &str,
    ) -> (usize, bool) {
        let attr = self.fail_or_mark_ambiguous_interaction_submissions_on_core_error_detailed(
            base_op, target_arg, message,
        );
        (attr.unlocked, attr.ambiguous_ticket.is_some())
    }

    /// Unlocks a uniquely-identifiable Core-accepted in-flight shared submission upon
    /// `CoreEvent::Error` (`P1-07`, `B03`).
    pub fn fail_interaction_submissions_on_core_error(
        &self,
        base_op: &str,
        target_arg: Option<&str>,
        message: &str,
    ) -> usize {
        self.fail_or_mark_ambiguous_interaction_submissions_on_core_error(
            base_op, target_arg, message,
        )
        .0
    }

    /// Returns `true` when `batch_seq` is still waiting unaccepted in `pending_backpressure` (`B04`, `P2-5`).
    pub fn is_import_batch_queued_unaccepted(&self, batch_seq: u64) -> bool {
        let Some(ordinal) = self
            .transient
            .borrow()
            .pending_import_batches
            .iter()
            .position(|&s| s == batch_seq)
        else {
            return false;
        };
        let bp_import_count = self
            .pending_backpressure
            .borrow()
            .iter()
            .filter(|e| matches!(e.command, UiCommand::ImportLocalSessions { .. }))
            .count();
        ordinal < bp_import_count
    }

    /// Returns `true` when any earlier mutating write command is waiting for manual retry/cancel (`B04`).
    pub fn has_manual_blocked_write_head(&self) -> bool {
        !self.exhausted_backpressure.borrow().is_empty()
    }

    /// Records that `batch_seq` has been confirmed accepted by Core and awaits its reply (`B05`).
    pub fn mark_import_batch_accepted(&self, batch_seq: u64) {
        self.mark_import_batch_accepted_with_items(batch_seq, &[]);
    }

    /// Records a Core-accepted import batch with its item keys/counts so late replies from an
    /// earlier `OutcomeUncertain` batch `A` cannot mis-settle a newer active batch `B` (`E07`).
    pub fn mark_import_batch_accepted_with_items(
        &self,
        batch_seq: u64,
        items: &[LocalSessionImportItem],
    ) {
        const MAX_TRACKED_ACCEPTED_IMPORT_BATCHES: usize = 16;
        let mut tr = self.transient.borrow_mut();
        tr.accepted_in_flight_import_seq = Some(batch_seq);
        tr.import_lagged_while_in_flight = false;
        let mut session_keys = BTreeSet::new();
        let mut external_ids = BTreeSet::new();
        for item in items {
            let clean_id = item.external_session_id.trim().to_owned();
            session_keys.insert((item.harness, clean_id.clone()));
            if !clean_id.is_empty() {
                external_ids.insert(clean_id);
            }
        }
        while tr.accepted_import_batches.len() >= MAX_TRACKED_ACCEPTED_IMPORT_BATCHES {
            if let Some(pos) = tr
                .accepted_import_batches
                .iter()
                .position(|b| b.marked_uncertain)
            {
                tr.accepted_import_batches.remove(pos);
                // J14: keep `ambiguous_import_terminal_credits` strictly conserved when evicting
                // an uncertain candidate at capacity so credits never exceed remaining uncertain batches.
                let remaining_uncertain = tr
                    .accepted_import_batches
                    .iter()
                    .filter(|b| b.marked_uncertain)
                    .count();
                tr.ambiguous_import_terminal_credits = tr
                    .ambiguous_import_terminal_credits
                    .min(remaining_uncertain);
            } else {
                let _ = tr.accepted_import_batches.pop_front();
            }
        }
        tr.accepted_import_batches.push_back(AcceptedImportBatch {
            seq: batch_seq,
            item_count: items.len(),
            session_keys,
            external_ids,
            marked_uncertain: false,
        });
    }

    /// Classifies and consumes one arriving `LocalSessionImportOutcome` against
    /// `accepted_import_batches` (`E07`, `G06`, `G07`).
    ///
    /// Enforces positive session-key / error-ID / total-count compatibility veto so an outcome
    /// with contradictory keys or counts can NEVER match an active batch by coincidence, preserves
    /// all potentially in-flight uncertain candidates across ambiguous terminal events via
    /// `ambiguous_import_terminal_credits`, and returns `LateUncertainBatch` (never `Unattributed`)
    /// whenever uncertain Core-accepted batches exist while a new batch may still be queued in
    /// backpressure.
    pub fn classify_and_consume_imported_outcome(
        &self,
        outcome: &LocalSessionImportOutcome,
    ) -> ImportOutcomeAttribution {
        let outcome_keys: BTreeSet<(HarnessKind, String)> = outcome
            .imported_threads
            .iter()
            .filter_map(|t| {
                t.native_session_id
                    .as_deref()
                    .map(|sid| (t.harness, sid.trim().to_owned()))
            })
            .collect();
        let outcome_total = outcome
            .imported_count
            .saturating_add(outcome.skipped_duplicate_count)
            .saturating_add(outcome.failed_count);
        let mut tr = self.transient.borrow_mut();

        if tr.accepted_import_batches.is_empty() {
            return ImportOutcomeAttribution::Unattributed;
        }

        let all_known_external_ids: BTreeSet<String> = tr
            .accepted_import_batches
            .iter()
            .flat_map(|b| b.external_ids.iter().cloned())
            .collect();

        let is_batch_compatible = |batch: &AcceptedImportBatch| -> bool {
            // Law B1: positive imported session-key veto.
            if !outcome_keys.is_empty()
                && !batch.session_keys.is_empty()
                && outcome_keys.iter().any(|k| !batch.session_keys.contains(k))
            {
                return false;
            }
            // Law B2: error-ID veto against all tracked batches' external IDs.
            if !outcome.errors.is_empty() && !batch.external_ids.is_empty() {
                for err in &outcome.errors {
                    let mentions_known_id = all_known_external_ids
                        .iter()
                        .any(|id| !id.is_empty() && err.contains(id.as_str()));
                    if mentions_known_id
                        && !batch
                            .external_ids
                            .iter()
                            .any(|id| !id.is_empty() && err.contains(id.as_str()))
                    {
                        return false;
                    }
                }
            }
            // Law B3 (P2-1): strict total item-count hard veto across all cases.
            if batch.item_count > 0 && outcome_total > 0 && outcome_total != batch.item_count {
                return false;
            }
            true
        };

        let active_idx = tr
            .accepted_import_batches
            .iter()
            .rposition(|b| !b.marked_uncertain);

        let Some(b_idx) = active_idx else {
            // G06: NO active Core-accepted batch exists (a newer batch B may still be sitting
            // unaccepted in `pending_backpressure`), while earlier uncertain accepted batch(es)
            // exist -> MUST return `LateUncertainBatch`, NEVER `Unattributed`!
            let compatible_u: Vec<usize> = tr
                .accepted_import_batches
                .iter()
                .enumerate()
                .filter_map(|(i, b)| is_batch_compatible(b).then_some(i))
                .collect();
            let u_seq = if compatible_u.len() == 1 {
                let pos = compatible_u[0];
                let seq = tr
                    .accepted_import_batches
                    .remove(pos)
                    .map(|b| b.seq)
                    .unwrap_or(0);
                tr.reconcile_uncertain_import_credits();
                seq
            } else if compatible_u.len() > 1 {
                let key_matches: Vec<usize> = if !outcome_keys.is_empty() {
                    compatible_u
                        .iter()
                        .copied()
                        .filter(|&i| {
                            outcome_keys
                                .iter()
                                .any(|k| tr.accepted_import_batches[i].session_keys.contains(k))
                        })
                        .collect()
                } else {
                    Vec::new()
                };
                if key_matches.len() == 1 {
                    let pos = key_matches[0];
                    let seq = tr
                        .accepted_import_batches
                        .remove(pos)
                        .map(|b| b.seq)
                        .unwrap_or(0);
                    tr.reconcile_uncertain_import_credits();
                    seq
                } else {
                    let seq = tr.accepted_import_batches[compatible_u[0]].seq;
                    tr.ambiguous_import_terminal_credits =
                        tr.ambiguous_import_terminal_credits.saturating_add(1);
                    tr.reconcile_uncertain_import_credits();
                    seq
                }
            } else {
                if tr.ambiguous_import_terminal_credits > 0 {
                    tr.ambiguous_import_terminal_credits -= 1;
                }
                tr.reconcile_uncertain_import_credits();
                0
            };
            return ImportOutcomeAttribution::LateUncertainBatch { seq: u_seq };
        };

        let b_seq = tr.accepted_import_batches[b_idx].seq;
        let b_compatible = is_batch_compatible(&tr.accepted_import_batches[b_idx]);
        let compatible_uncertain: Vec<usize> = tr
            .accepted_import_batches
            .iter()
            .enumerate()
            .filter_map(|(i, b)| (b.marked_uncertain && is_batch_compatible(b)).then_some(i))
            .collect();

        // Law B: if active batch `C` is positively vetoed (`!b_compatible`), this outcome 100%
        // CANNOT belong to `C` — NEVER settle `C`!
        if !b_compatible {
            let u_seq = if compatible_uncertain.len() == 1 {
                let pos = compatible_uncertain[0];
                let seq = tr
                    .accepted_import_batches
                    .remove(pos)
                    .map(|b| b.seq)
                    .unwrap_or(0);
                tr.reconcile_uncertain_import_credits();
                seq
            } else if compatible_uncertain.len() > 1 {
                let key_matches: Vec<usize> = if !outcome_keys.is_empty() {
                    compatible_uncertain
                        .iter()
                        .copied()
                        .filter(|&i| {
                            outcome_keys
                                .iter()
                                .any(|k| tr.accepted_import_batches[i].session_keys.contains(k))
                        })
                        .collect()
                } else {
                    Vec::new()
                };
                if key_matches.len() == 1 {
                    let pos = key_matches[0];
                    let seq = tr
                        .accepted_import_batches
                        .remove(pos)
                        .map(|b| b.seq)
                        .unwrap_or(0);
                    tr.reconcile_uncertain_import_credits();
                    seq
                } else {
                    let seq = tr.accepted_import_batches[compatible_uncertain[0]].seq;
                    tr.ambiguous_import_terminal_credits =
                        tr.ambiguous_import_terminal_credits.saturating_add(1);
                    tr.reconcile_uncertain_import_credits();
                    seq
                }
            } else {
                if tr.ambiguous_import_terminal_credits > 0 {
                    tr.ambiguous_import_terminal_credits -= 1;
                }
                tr.reconcile_uncertain_import_credits();
                0
            };
            return ImportOutcomeAttribution::LateUncertainBatch { seq: u_seq };
        }

        // Active batch `C` IS compatible and NO uncertain batch is compatible -> uniquely `C`!
        if compatible_uncertain.is_empty() {
            let _ = tr.accepted_import_batches.remove(b_idx);
            tr.reconcile_uncertain_import_credits();
            return ImportOutcomeAttribution::ActiveBatch { seq: b_seq };
        }

        // Both active `C` AND at least one uncertain batch `U` are compatible: check whether
        // positive key or error-ID evidence uniquely distinguishes `C` vs `U`.
        if !outcome_keys.is_empty() {
            let b_has_key = outcome_keys
                .iter()
                .any(|k| tr.accepted_import_batches[b_idx].session_keys.contains(k));
            let u_key_matches: Vec<usize> = compatible_uncertain
                .iter()
                .copied()
                .filter(|&i| {
                    outcome_keys
                        .iter()
                        .any(|k| tr.accepted_import_batches[i].session_keys.contains(k))
                })
                .collect();
            if b_has_key && u_key_matches.is_empty() {
                let _ = tr.accepted_import_batches.remove(b_idx);
                tr.reconcile_uncertain_import_credits();
                return ImportOutcomeAttribution::ActiveBatch { seq: b_seq };
            }
            if !b_has_key && u_key_matches.len() == 1 {
                let u_seq = tr
                    .accepted_import_batches
                    .remove(u_key_matches[0])
                    .map(|b| b.seq)
                    .unwrap_or(0);
                tr.reconcile_uncertain_import_credits();
                return ImportOutcomeAttribution::LateUncertainBatch { seq: u_seq };
            }
        }

        if !outcome.errors.is_empty() {
            let b_err_matches = outcome.errors.iter().any(|err| {
                tr.accepted_import_batches[b_idx]
                    .external_ids
                    .iter()
                    .any(|id| !id.is_empty() && err.contains(id.as_str()))
            });
            let u_err_matches: Vec<usize> = compatible_uncertain
                .iter()
                .copied()
                .filter(|&i| {
                    outcome.errors.iter().any(|err| {
                        tr.accepted_import_batches[i]
                            .external_ids
                            .iter()
                            .any(|id| !id.is_empty() && err.contains(id.as_str()))
                    })
                })
                .collect();
            if b_err_matches && u_err_matches.is_empty() {
                let _ = tr.accepted_import_batches.remove(b_idx);
                tr.reconcile_uncertain_import_credits();
                return ImportOutcomeAttribution::ActiveBatch { seq: b_seq };
            }
            if !b_err_matches && u_err_matches.len() == 1 {
                let u_seq = tr
                    .accepted_import_batches
                    .remove(u_err_matches[0])
                    .map(|b| b.seq)
                    .unwrap_or(0);
                tr.reconcile_uncertain_import_credits();
                return ImportOutcomeAttribution::LateUncertainBatch { seq: u_seq };
            }
        }

        // Law A: truly indeterminate attribution between compatible uncertain candidate(s) and
        // active `C`: mark `C` uncertain, RETAIN all uncertain candidates (never blindly delete
        // oldest `A`), and record 1 unattributed terminal credit!
        if let Some(b_entry) = tr.accepted_import_batches.get_mut(b_idx) {
            b_entry.marked_uncertain = true;
        }
        let u_seq = tr.accepted_import_batches[compatible_uncertain[0]].seq;
        tr.ambiguous_import_terminal_credits =
            tr.ambiguous_import_terminal_credits.saturating_add(1);
        tr.reconcile_uncertain_import_credits();
        ImportOutcomeAttribution::AmbiguousWithActiveBatch {
            uncertain_seq: u_seq,
            active_seq: b_seq,
        }
    }

    /// Classifies and consumes a batchless `CoreEvent::Error("ImportLocalSessions*")` against
    /// `accepted_import_batches` (`E07`, `G06`, `G07`).
    ///
    /// Law A: when both uncertain batch(es) and an active batch exist, marks the active batch
    /// uncertain and increments `ambiguous_import_terminal_credits` WITHOUT deleting old
    /// uncertain candidates (because the error may have terminated the newer batch while the
    /// older batch is still running in Core).
    pub fn classify_and_consume_import_error(&self) -> ImportOutcomeAttribution {
        let mut tr = self.transient.borrow_mut();
        let active_idx = tr
            .accepted_import_batches
            .iter()
            .rposition(|b| !b.marked_uncertain);
        let first_uncertain = tr
            .accepted_import_batches
            .iter()
            .position(|b| b.marked_uncertain);
        match (active_idx, first_uncertain) {
            (Some(b_idx), Some(u_idx)) => {
                let active_seq = tr.accepted_import_batches[b_idx].seq;
                let uncertain_seq = tr.accepted_import_batches[u_idx].seq;
                if let Some(b_entry) = tr.accepted_import_batches.get_mut(b_idx) {
                    b_entry.marked_uncertain = true;
                }
                tr.ambiguous_import_terminal_credits =
                    tr.ambiguous_import_terminal_credits.saturating_add(1);
                tr.reconcile_uncertain_import_credits();
                ImportOutcomeAttribution::AmbiguousWithActiveBatch {
                    uncertain_seq,
                    active_seq,
                }
            }
            (Some(b_idx), None) => {
                let seq = tr
                    .accepted_import_batches
                    .remove(b_idx)
                    .map(|b| b.seq)
                    .unwrap_or(0);
                tr.reconcile_uncertain_import_credits();
                ImportOutcomeAttribution::ActiveBatch { seq }
            }
            (None, Some(u_idx)) => {
                // G06 + G07: only uncertain accepted batch(es) exist (any newer batch B may still
                // be queued unaccepted in `pending_backpressure`) -> return `LateUncertainBatch`!
                let uncertain_count = tr
                    .accepted_import_batches
                    .iter()
                    .filter(|b| b.marked_uncertain)
                    .count();
                let u_seq = if uncertain_count == 1 {
                    let seq = tr
                        .accepted_import_batches
                        .remove(u_idx)
                        .map(|b| b.seq)
                        .unwrap_or(0);
                    tr.reconcile_uncertain_import_credits();
                    seq
                } else {
                    let seq = tr.accepted_import_batches[u_idx].seq;
                    tr.ambiguous_import_terminal_credits =
                        tr.ambiguous_import_terminal_credits.saturating_add(1);
                    tr.reconcile_uncertain_import_credits();
                    seq
                };
                ImportOutcomeAttribution::LateUncertainBatch { seq: u_seq }
            }
            (None, None) => ImportOutcomeAttribution::Unattributed,
        }
    }

    /// Clears any accepted-in-flight import tracking once a terminal event arrives (`B05`).
    pub fn clear_accepted_in_flight_import(&self) {
        let mut tr = self.transient.borrow_mut();
        tr.accepted_in_flight_import_seq = None;
        tr.import_lagged_while_in_flight = false;
    }

    /// Marks an accepted in-flight import as lagged so the next `InitialStateLoaded` snapshot
    /// unlocks the modal into `OutcomeUncertain` rather than stranding it (`B05`).
    pub fn mark_import_lagged_if_in_flight(&self) -> bool {
        let mut tr = self.transient.borrow_mut();
        if tr.accepted_in_flight_import_seq.is_some() {
            tr.import_lagged_while_in_flight = true;
            true
        } else {
            false
        }
    }

    /// Records an outcome-uncertain unlock notice for an accepted import batch (`B05`, `E07`).
    /// Preserves the batch in `accepted_import_batches` with `marked_uncertain = true` so its
    /// late completion/error cannot hijack a subsequent active batch `B`.
    pub fn record_import_uncertain_outcome(&self, batch_seq: u64, reason: String) {
        let mut tr = self.transient.borrow_mut();
        let effective_seq = if batch_seq > 0 {
            batch_seq
        } else {
            tr.import_dispatch_seq = tr.import_dispatch_seq.saturating_add(1);
            tr.import_dispatch_seq
        };
        for batch in tr.accepted_import_batches.iter_mut() {
            if batch.seq == effective_seq || !batch.marked_uncertain {
                batch.marked_uncertain = true;
            }
        }
        tr.accepted_in_flight_import_seq = None;
        tr.import_lagged_while_in_flight = false;
        tr.last_import_dispatch_receipt = None;
        tr.import_uncertain_outcome = Some((effective_seq, reason));
    }

    /// Allocates the next monotonic `import_dispatch_seq` before dispatching an import batch (`P1-2`).
    pub fn allocate_import_dispatch_seq(&self) -> u64 {
        let mut tr = self.transient.borrow_mut();
        tr.import_dispatch_seq = tr.import_dispatch_seq.saturating_add(1);
        tr.import_terminal_failure = None;
        tr.import_dispatch_seq
    }

    /// Records a monotonic `UiCommand::ImportLocalSessions` dispatch receipt (`P1-13`).
    pub fn record_import_dispatch_receipt(
        &self,
        outcome: ImportDispatchOutcome,
    ) -> ImportDispatchReceipt {
        let seq = self.allocate_import_dispatch_seq();
        self.record_import_dispatch_receipt_with_seq(seq, outcome)
    }

    /// Records an import dispatch receipt bound to pre-allocated `seq` (`P1-2`).
    pub fn record_import_dispatch_receipt_with_seq(
        &self,
        seq: u64,
        outcome: ImportDispatchOutcome,
    ) -> ImportDispatchReceipt {
        let mut tr = self.transient.borrow_mut();
        if seq > tr.import_dispatch_seq {
            tr.import_dispatch_seq = seq;
        }
        let receipt = ImportDispatchReceipt { seq, outcome };
        tr.last_import_dispatch_receipt = Some(receipt.clone());
        receipt
    }

    /// Clears `last_import_dispatch_receipt` after an import batch reaches a terminal state (`P1-2`).
    pub fn clear_import_dispatch_receipt(&self) {
        self.transient.borrow_mut().last_import_dispatch_receipt = None;
    }

    /// Clears `last_import_dispatch_receipt` ONLY when its `seq == expected_seq` (`P1-2`).
    pub fn clear_import_dispatch_receipt_if_seq(&self, expected_seq: u64) {
        let mut tr = self.transient.borrow_mut();
        if tr
            .last_import_dispatch_receipt
            .as_ref()
            .is_some_and(|r| r.seq == expected_seq)
        {
            tr.last_import_dispatch_receipt = None;
        }
    }

    /// Records a queued `ImportLocalSessions` batch_seq in `pending_import_batches` (`P1-2`).
    pub fn push_pending_import_batch(&self, batch_seq: u64) {
        self.transient
            .borrow_mut()
            .pending_import_batches
            .push_back(batch_seq);
    }

    /// Pops the oldest pending import batch_seq when accepted by Core (`P1-2`).
    pub fn pop_pending_import_batch(&self) -> Option<u64> {
        self.transient
            .borrow_mut()
            .pending_import_batches
            .pop_front()
    }

    /// Moves the oldest pending import batch_seq into `exhausted_import_batches` (`P1-2`).
    pub fn move_pending_import_batch_to_exhausted(&self) -> Option<u64> {
        let mut tr = self.transient.borrow_mut();
        let seq = tr.pending_import_batches.pop_front()?;
        tr.exhausted_import_batches.push_back(seq);
        Some(seq)
    }

    /// Prepends all `exhausted_import_batches` back onto `pending_import_batches` on manual retry (`P1-2`).
    pub fn prepend_exhausted_import_batches_to_pending(&self) {
        let mut tr = self.transient.borrow_mut();
        let mut restored = std::mem::take(&mut tr.exhausted_import_batches);
        restored.append(&mut tr.pending_import_batches);
        tr.pending_import_batches = restored;
    }

    /// Removes and returns the `ordinal`-th exhausted import batch_seq (falling back to pending if
    /// moved manually in tests) (`P1-2`).
    pub fn remove_exhausted_import_batch_at(&self, ordinal: usize) -> Option<u64> {
        let mut tr = self.transient.borrow_mut();
        if ordinal < tr.exhausted_import_batches.len() {
            tr.exhausted_import_batches.remove(ordinal)
        } else {
            tr.pending_import_batches.pop_front()
        }
    }

    /// Drains all queued import batch_seqs across both pending and exhausted queues (`P1-2`).
    pub fn drain_all_queued_import_batches(&self) -> Vec<u64> {
        let mut tr = self.transient.borrow_mut();
        let mut out: Vec<u64> = tr.exhausted_import_batches.drain(..).collect();
        out.extend(tr.pending_import_batches.drain(..));
        out
    }

    /// Records a terminal disconnect or backpressure-cancellation failure for an import batch (`P1-13`).
    pub fn record_import_terminal_failure(&self, seq: u64, reason: String) {
        let mut tr = self.transient.borrow_mut();
        let effective_seq = if seq > 0 {
            seq
        } else {
            tr.import_dispatch_seq = tr.import_dispatch_seq.saturating_add(1);
            tr.import_dispatch_seq
        };
        tr.import_terminal_failure = Some((effective_seq, reason));
    }

    /// Clears any recorded terminal import failure (`P1-13`).
    pub fn clear_import_terminal_failure(&self) {
        self.transient.borrow_mut().import_terminal_failure = None;
    }

    /// Sets `session_tab_active` authoritatively in `UiPreferences` and synchronizes memory
    /// `session_tabs` and `model` retention sets (`R2-06`, used e.g. for honest `None` on 64-cap).
    pub fn set_session_tab_active_authoritative(&self, active: Option<String>) {
        update_ui_preferences_if_changed(|prefs| prefs.set_session_tab_active(active.clone()));
        let synced = self.sync_preferences_from_authoritative();
        self.session_tabs
            .borrow_mut()
            .sync_from_preferences(&synced);
    }

    /// Single authoritative session-tab activation (`R2-06`): activates `key` if present (or opens
    /// under cap) and synchronizes memory, preferences, and model retention sets.
    pub fn activate_session_tab(&self, key: &str) -> bool {
        self.open_and_activate_session_tab(key.to_owned())
    }

    /// Single authoritative session-tab close (`R2-06`): removes `key` from `UiPreferences`,
    /// selects the neighbor active key deterministically, pushes `key` onto the independent undo
    /// stack, and derives `session_tabs` + `model` retention from the authoritative snapshot.
    pub fn close_session_tab_authoritative(&self, key: &str) -> Option<String> {
        let mut removed = false;
        let mut next_active = None;
        update_ui_preferences_if_changed(|prefs| {
            let Some(pos) = prefs.session_tabs.iter().position(|k| k == key) else {
                return false;
            };
            let was_active = prefs.session_tab_active.as_deref() == Some(key);
            prefs.session_tabs.remove(pos);
            removed = true;
            if was_active {
                let candidate = if pos < prefs.session_tabs.len() {
                    prefs.session_tabs.get(pos).cloned()
                } else {
                    prefs.session_tabs.last().cloned()
                };
                prefs.session_tab_active = candidate;
            }
            next_active = prefs.session_tab_active.clone();
            true
        });
        if removed {
            self.session_tabs
                .borrow_mut()
                .record_closed_for_undo(key.to_owned());
        }
        let synced = self.sync_preferences_from_authoritative();
        self.session_tabs
            .borrow_mut()
            .sync_from_preferences(&synced);
        if removed { next_active } else { None }
    }

    /// Returns whether `host_id` is permitted to open a remote thread (`R2-06`):
    /// before an authoritative paired-peer snapshot/list has been loaded, startup opens remain
    /// permitted; once authoritative, `host_id` must exist in `model.paired_peers` with `!revoked`.
    pub fn is_remote_host_valid_for_open(&self, host_id: &str) -> bool {
        !self.paired_peers_authoritative.get()
            || self
                .model
                .borrow()
                .paired_peers
                .iter()
                .any(|p| p.host_id == host_id && !p.revoked)
    }

    fn sync_in_flight_remote_open_key(&self, key: &(String, String)) {
        let active = self.accepted_remote_opens.borrow().contains_key(key)
            || self.backpressured_remote_opens.borrow().contains_key(key)
            || self.pending_effect_remote_opens.borrow().contains_key(key);
        let mut opens = self.in_flight_remote_opens.borrow_mut();
        if active {
            opens.insert(key.clone());
        } else {
            opens.remove(key);
        }
    }

    /// Records a reducer-emitted `OpenRemoteThread` effect before it reaches the dispatcher (`R2-03`).
    pub fn record_pending_effect_remote_open(&self, host_id: String, thread_id: String) {
        let key = (host_id, thread_id);
        {
            let mut pending = self.pending_effect_remote_opens.borrow_mut();
            let entry = pending.entry(key.clone()).or_insert(0);
            *entry = entry.saturating_add(1).min(MAX_REMOTE_OPEN_COUNT_PER_KEY);
        }
        self.sync_in_flight_remote_open_key(&key);
    }

    /// Releases one reducer-emitted `OpenRemoteThread` effect that was pruned, deduplicated, or
    /// rejected before Core acceptance without ever touching `accepted_remote_opens` (`R2-03`).
    pub fn release_pending_effect_remote_open(&self, host_id: &str, thread_id: &str) {
        let key = (host_id.to_owned(), thread_id.to_owned());
        {
            let mut pending = self.pending_effect_remote_opens.borrow_mut();
            let _ = decrement_remote_open_count(&mut pending, &key);
        }
        self.sync_in_flight_remote_open_key(&key);
    }

    fn insert_accepted_remote_open_bounded(&self, key: (String, String)) {
        let active_key = self
            .model
            .borrow()
            .active_remote_thread
            .as_ref()
            .map(|v| (v.host_id.clone(), v.summary.thread_id.clone()));
        let selected_key = self.latest_selection.borrow().as_ref().and_then(|sel| {
            if let LatestSelectionTarget::Thread {
                host_id: Some(h),
                thread_id,
                ..
            } = sel
            {
                Some((h.clone(), thread_id.clone()))
            } else {
                None
            }
        });
        let mut protected_hosts: HashSet<String> = HashSet::new();
        if let Some(p) = self.pending_thread_create.borrow().as_ref()
            && let Some(ref h) = p.host_id
        {
            protected_hosts.insert(h.clone());
        }
        for ((h, _), q) in self.unresolved_expired_remote_creates.borrow().iter() {
            if !q.is_empty() {
                protected_hosts.insert(h.clone());
            }
        }
        let mut evicted: Vec<(String, String)> = Vec::new();
        {
            let mut accepted = self.accepted_remote_opens.borrow_mut();
            let mut order = self.accepted_remote_open_order.borrow_mut();
            let bp = self.backpressured_remote_opens.borrow();
            let pending_eff = self.pending_effect_remote_opens.borrow();
            let opened = self.opened_unclosed_streams.borrow();
            if let Some(count) = accepted.get_mut(&key) {
                *count = count.saturating_add(1).min(MAX_REMOTE_OPEN_COUNT_PER_KEY);
            } else {
                while accepted.len() >= MAX_ACCEPTED_REMOTE_OPEN_KEYS {
                    // R-205h R2 P1: NEVER evict any key that is active, selected, linked to
                    // backpressured/pending-effect/opened-stream tracking, or belongs to a host
                    // with an active `pending_thread_create` or non-empty
                    // `unresolved_expired_remote_creates`. If all keys are protected, allow
                    // temporary growth above the cap until an unprotected key exists.
                    let evict_pos = order.iter().position(|k| {
                        accepted.contains_key(k)
                            && active_key.as_ref() != Some(k)
                            && selected_key.as_ref() != Some(k)
                            && !bp.contains_key(k)
                            && !pending_eff.contains_key(k)
                            && !opened.contains_key(k)
                            && !protected_hosts.contains(&k.0)
                    });
                    let Some(pos) = evict_pos else {
                        break;
                    };
                    if let Some(old_key) = order.remove(pos)
                        && accepted.remove(&old_key).is_some()
                    {
                        evicted.push(old_key);
                    }
                }
                accepted.insert(key.clone(), 1);
                order.retain(|k| k != &key);
                order.push_back(key.clone());
            }
        }
        for old_key in evicted {
            self.evicted_remote_open_keys
                .borrow_mut()
                .insert(old_key.clone(), MAX_REMOTE_STREAM_AUX_KEYS);
            self.sync_in_flight_remote_open_key(&old_key);
        }
        self.sync_in_flight_remote_open_key(&key);
    }

    /// Returns whether `(host_id, thread_id)` was previously evicted from `accepted_remote_opens`
    /// and retained in the bounded conservative provenance ring (`R2-03`, R-205h R2).
    pub fn is_evicted_remote_open(&self, host_id: &str, thread_id: &str) -> bool {
        self.evicted_remote_open_keys
            .borrow()
            .contains(&(host_id.to_owned(), thread_id.to_owned()))
    }

    /// Records one Core-accepted `OpenRemoteThread` (`Queued | Coalesced`), transferring any
    /// matching pending-effect token without double-counting (`R2-03`, `P2-1`).
    pub fn record_accepted_remote_open(&self, host_id: String, thread_id: String) {
        let key = (host_id, thread_id);
        {
            let mut pending = self.pending_effect_remote_opens.borrow_mut();
            let _ = decrement_remote_open_count(&mut pending, &key);
        }
        self.insert_accepted_remote_open_bounded(key);
    }

    /// Records one backpressured `OpenRemoteThread` queued in `pending_backpressure`, transferring
    /// any matching pending-effect token without touching `accepted_remote_opens` (`R2-03`, `P2-1`).
    pub fn record_backpressured_remote_open(&self, host_id: String, thread_id: String) {
        let key = (host_id, thread_id);
        {
            let mut pending = self.pending_effect_remote_opens.borrow_mut();
            let _ = decrement_remote_open_count(&mut pending, &key);
        }
        {
            let mut bp = self.backpressured_remote_opens.borrow_mut();
            let entry = bp.entry(key.clone()).or_insert(0);
            *entry = entry.saturating_add(1).min(MAX_REMOTE_OPEN_COUNT_PER_KEY);
        }
        self.sync_in_flight_remote_open_key(&key);
    }

    /// Transfers one backpressured `OpenRemoteThread` into `accepted_remote_opens` upon retry
    /// acceptance (`R2-03`, `P2-1`).
    pub fn promote_backpressured_remote_open_to_accepted(
        &self,
        host_id: String,
        thread_id: String,
    ) {
        let key = (host_id, thread_id);
        {
            let mut bp = self.backpressured_remote_opens.borrow_mut();
            let _ = decrement_remote_open_count(&mut bp, &key);
        }
        self.insert_accepted_remote_open_bounded(key);
    }

    /// Releases one dropped or retry-exhausted backpressured `OpenRemoteThread` without ever
    /// touching `accepted_remote_opens` (`R2-03`, `P2-1`).
    pub fn release_backpressured_remote_open(&self, host_id: &str, thread_id: &str) {
        let key = (host_id.to_owned(), thread_id.to_owned());
        {
            let mut bp = self.backpressured_remote_opens.borrow_mut();
            let _ = decrement_remote_open_count(&mut bp, &key);
        }
        self.sync_in_flight_remote_open_key(&key);
    }

    /// Consumes strictly ONE accepted `OpenRemoteThread` token on `RemoteThreadOpened` or
    /// pre-open `CoreEvent::Error("OpenRemoteThread" | "RemoteThreadStream")` (`R2-03`, `P2-1`),
    /// falling back to one pending-effect token only if an effect was never passed through the
    /// dispatcher.
    pub fn consume_accepted_remote_open(&self, host_id: &str, thread_id: &str) -> bool {
        let key = (host_id.to_owned(), thread_id.to_owned());
        let (consumed_accepted, removed_accepted_key) = {
            let mut accepted = self.accepted_remote_opens.borrow_mut();
            let c = decrement_remote_open_count(&mut accepted, &key);
            (c, c && !accepted.contains_key(&key))
        };
        if removed_accepted_key {
            self.accepted_remote_open_order
                .borrow_mut()
                .retain(|k| k != &key);
        }
        let consumed = consumed_accepted || {
            let mut pending = self.pending_effect_remote_opens.borrow_mut();
            decrement_remote_open_count(&mut pending, &key)
        };
        if consumed {
            self.sync_in_flight_remote_open_key(&key);
        }
        consumed
    }

    /// Records that a remote stream for `(host_id, thread_id)` has emitted `RemoteThreadOpened`
    /// so any subsequent `Error("RemoteThreadStream(host/tid)")` on that already-opened stream
    /// decrements `opened_unclosed_streams` instead of consuming a newer accepted open token
    /// (`R2-03`, R-205h P1). Enforces `MAX_REMOTE_STREAM_AUX_KEYS` by evicting the oldest
    /// non-active, non-selected key into `uncertain_opened_streams`.
    pub fn record_opened_remote_stream(&self, host_id: String, thread_id: String) {
        let key = (host_id, thread_id);
        let active_key = self
            .model
            .borrow()
            .active_remote_thread
            .as_ref()
            .map(|v| (v.host_id.clone(), v.summary.thread_id.clone()));
        let selected_key = self.latest_selection.borrow().as_ref().and_then(|sel| {
            if let LatestSelectionTarget::Thread {
                host_id: Some(h),
                thread_id,
                ..
            } = sel
            {
                Some((h.clone(), thread_id.clone()))
            } else {
                None
            }
        });
        let mut evicted: Vec<(String, String)> = Vec::new();
        {
            let mut opened = self.opened_unclosed_streams.borrow_mut();
            let mut order = self.opened_unclosed_stream_order.borrow_mut();
            if let Some(count) = opened.get_mut(&key) {
                *count = count.saturating_add(1).min(MAX_REMOTE_OPEN_COUNT_PER_KEY);
            } else {
                while opened.len() >= MAX_REMOTE_STREAM_AUX_KEYS {
                    let evict_pos = order.iter().position(|k| {
                        opened.contains_key(k)
                            && active_key.as_ref() != Some(k)
                            && selected_key.as_ref() != Some(k)
                    });
                    let Some(pos) = evict_pos else {
                        break;
                    };
                    if let Some(old_key) = order.remove(pos)
                        && opened.remove(&old_key).is_some()
                    {
                        evicted.push(old_key);
                    }
                }
                opened.insert(key.clone(), 1);
                order.retain(|k| k != &key);
                order.push_back(key);
            }
        }
        if !evicted.is_empty() {
            let mut uncertain = self.uncertain_opened_streams.borrow_mut();
            for old_key in evicted {
                uncertain.insert(old_key, MAX_REMOTE_STREAM_AUX_KEYS);
            }
        }
    }

    /// Consumes one already-opened stream count on `RemoteThreadClosed` or post-open
    /// `CoreEvent::Error("RemoteThreadStream(host/tid)")` (`R2-03`, R-205h P1).
    pub fn consume_opened_remote_stream(&self, host_id: &str, thread_id: &str) -> bool {
        let key = (host_id.to_owned(), thread_id.to_owned());
        let (consumed, removed_key) = {
            let mut opened = self.opened_unclosed_streams.borrow_mut();
            let c = decrement_remote_open_count(&mut opened, &key);
            (c, c && !opened.contains_key(&key))
        };
        if removed_key {
            self.opened_unclosed_stream_order
                .borrow_mut()
                .retain(|k| k != &key);
        }
        if consumed {
            self.maybe_reset_remote_stream_mirror_uncertain();
        }
        consumed
    }

    /// Records a remote stream whose `RemoteThreadOpened` event was dropped by recovery (`DropStale`
    /// or `DropAmbiguousAndRefetch`) so a subsequent `Error("RemoteThreadStream(host/tid)")` never
    /// consumes a newer accepted open token (`R2-03`, R-205h R2).
    pub fn record_uncertain_opened_stream(&self, host_id: String, thread_id: String) {
        self.uncertain_opened_streams
            .borrow_mut()
            .insert((host_id, thread_id), MAX_REMOTE_STREAM_AUX_KEYS);
    }

    /// Consumes a recorded uncertain opened-stream marker for `(host_id, thread_id)` (`R2-03`,
    /// R-205h R2).
    pub fn consume_uncertain_opened_stream(&self, host_id: &str, thread_id: &str) -> bool {
        self.uncertain_opened_streams
            .borrow_mut()
            .remove(&(host_id.to_owned(), thread_id.to_owned()))
    }

    /// Marks the opened-stream mirror uncertain after `SubscriberFrame::Lagged` (`R2-03`, R-205h R2).
    pub fn mark_remote_stream_mirror_uncertain(&self) {
        self.remote_stream_mirror_uncertain.set(true);
    }

    /// Automatically resets [`Self::remote_stream_mirror_uncertain`] once no tracked remote opens,
    /// opened streams, or pending/unresolved remote creations remain (`R2-03`, R-205h R2).
    pub fn maybe_reset_remote_stream_mirror_uncertain(&self) {
        if !self.remote_stream_mirror_uncertain.get() {
            return;
        }
        let no_pending_remote_create = self
            .pending_thread_create
            .borrow()
            .as_ref()
            .is_none_or(|p| p.origin != PendingCreateOrigin::Remote);
        let no_unresolved = self
            .unresolved_expired_remote_creates
            .borrow()
            .values()
            .all(VecDeque::is_empty);
        if self.accepted_remote_opens.borrow().is_empty()
            && self.opened_unclosed_streams.borrow().is_empty()
            && self.backpressured_remote_opens.borrow().is_empty()
            && self.pending_effect_remote_opens.borrow().is_empty()
            && self.uncertain_opened_streams.borrow().is_empty()
            && self.evicted_remote_open_keys.borrow().is_empty()
            && no_pending_remote_create
            && no_unresolved
        {
            self.remote_stream_mirror_uncertain.set(false);
        }
    }

    /// Clears all accepted, evicted, opened-stream, uncertain-stream, backpressured,
    /// pending-effect, and derived in-flight remote open markers belonging to any host in `hosts`
    /// (`R2-03`, `R2-06`).
    pub fn clear_remote_opens_for_hosts(&self, hosts: &[String]) {
        if hosts.is_empty() {
            return;
        }
        self.accepted_remote_opens
            .borrow_mut()
            .retain(|(h, _), _| !hosts.iter().any(|target| target == h));
        self.accepted_remote_open_order
            .borrow_mut()
            .retain(|(h, _)| !hosts.iter().any(|target| target == h));
        self.evicted_remote_open_keys
            .borrow_mut()
            .retain_hosts(|h| !hosts.iter().any(|target| target == h));
        self.opened_unclosed_streams
            .borrow_mut()
            .retain(|(h, _), _| !hosts.iter().any(|target| target == h));
        self.opened_unclosed_stream_order
            .borrow_mut()
            .retain(|(h, _)| !hosts.iter().any(|target| target == h));
        self.uncertain_opened_streams
            .borrow_mut()
            .retain_hosts(|h| !hosts.iter().any(|target| target == h));
        self.backpressured_remote_opens
            .borrow_mut()
            .retain(|(h, _), _| !hosts.iter().any(|target| target == h));
        self.pending_effect_remote_opens
            .borrow_mut()
            .retain(|(h, _), _| !hosts.iter().any(|target| target == h));
        self.in_flight_remote_opens
            .borrow_mut()
            .retain(|(h, _)| !hosts.iter().any(|target| target == h));
        {
            let mut tr = self.transient.borrow_mut();
            tr.last_authoritative_remote_pending
                .retain(|(h, _), _| !hosts.iter().any(|target| target == h));
            tr.last_authoritative_remote_pending_order
                .retain(|(h, _)| !hosts.iter().any(|target| target == h));
            tr.accepted_remote_reconcile_opens
                .retain(|(h, _), _| !hosts.iter().any(|target| target == h));
            tr.queued_remote_reconcile_opens
                .retain(|(h, _), _| !hosts.iter().any(|target| target == h));
            tr.deferred_remote_reconcile_tickets
                .retain(|(h, _), _| !hosts.iter().any(|target| target == h));
            tr.remote_unsettled_write_counts
                .retain(|(h, _), _| !hosts.iter().any(|target| target == h));
            tr.remote_unattributed_error_counts
                .retain(|(h, _), _| !hosts.iter().any(|target| target == h));
            tr.deferred_wire_reconcile_snapshots
                .retain(|(h, _), _| !hosts.iter().any(|target| target == h));
            tr.protected_remote_writes.retain(|k, _| {
                k.host_id
                    .as_deref()
                    .is_none_or(|h| !hosts.iter().any(|target| target == h))
            });
            tr.unobserved_remote_rpc_attempts
                .retain(|(h, _), _| !hosts.iter().any(|target| target == h));
            if tr
                .reopening_active_remote_without_selection
                .as_ref()
                .is_some_and(|(h, _)| hosts.iter().any(|target| target == h))
            {
                tr.reopening_active_remote_without_selection = None;
            }
        }
        let _ = self.drain_serialized_remote_interactions_for_hosts(
            hosts,
            "远端主机已移除或吊销，排队等待中的交互已取消",
        );
        self.maybe_reset_remote_stream_mirror_uncertain();
    }

    /// Single authoritative session-tab undo restore (`R2-06`): discards any closed undo entries
    /// whose remote host is currently removed or revoked (never writing them to preferences or
    /// activating them), then restores the top valid key through the 64-cap authoritative path.
    /// Returns `(restored_key, mutated)` so callers also mark `dirty.session_tabs` when only
    /// invalid entries were purged (`R-205h P2-1`).
    pub fn reopen_closed_session_tab_authoritative_with_change(&self) -> (Option<String>, bool) {
        let mut purged_invalid = false;
        loop {
            let Some(candidate) = self.session_tabs.borrow().closed_stack.last().cloned() else {
                return (None, purged_invalid);
            };
            if let Some(rest) = candidate.strip_prefix("remote:")
                && let Some((host_id, _)) = rest.split_once(':')
                && !self.is_remote_host_valid_for_open(host_id)
            {
                let _ = self.session_tabs.borrow_mut().closed_stack.pop();
                purged_invalid = true;
                continue;
            }
            if !self.open_and_activate_session_tab(candidate.clone()) {
                return (None, purged_invalid);
            }
            let _ = self.session_tabs.borrow_mut().closed_stack.pop();
            return (Some(candidate), true);
        }
    }

    /// Single authoritative session-tab undo restore (`R2-06`).
    pub fn reopen_closed_session_tab_authoritative(&self) -> Option<String> {
        self.reopen_closed_session_tab_authoritative_with_change().0
    }

    /// Authoritatively purges all open tabs, active selection key, and closed-tab undo stack
    /// entries belonging to any remote host in `hosts` (`R2-06`).
    pub fn remove_remote_hosts_from_session_tabs_authoritative(&self, hosts: &[String]) -> bool {
        if hosts.is_empty() {
            return false;
        }
        let matches_host = |key: &str| {
            key.strip_prefix("remote:")
                .and_then(|rest| rest.split_once(':'))
                .is_some_and(|(h, _)| hosts.iter().any(|target| target == h))
        };
        let prefs_changed = update_ui_preferences_if_changed(|prefs| {
            let before = prefs.session_tabs.len();
            let active_removed = prefs
                .session_tab_active
                .as_deref()
                .is_some_and(matches_host);
            let active_pos = prefs
                .session_tab_active
                .as_deref()
                .and_then(|a| prefs.session_tabs.iter().position(|k| k == a));
            prefs.session_tabs.retain(|k| !matches_host(k));
            if active_removed {
                let next = active_pos
                    .and_then(|pos| {
                        if pos < prefs.session_tabs.len() {
                            prefs.session_tabs.get(pos).cloned()
                        } else {
                            prefs.session_tabs.last().cloned()
                        }
                    })
                    .or_else(|| prefs.session_tabs.first().cloned());
                prefs.session_tab_active = next;
            }
            prefs.session_tabs.len() != before || active_removed
        });
        let stack_changed = {
            let mut tabs = self.session_tabs.borrow_mut();
            let before = tabs.closed_stack.len();
            tabs.closed_stack.retain(|k| !matches_host(k));
            tabs.closed_stack.len() != before
        };
        let synced = self.sync_preferences_from_authoritative();
        self.session_tabs
            .borrow_mut()
            .sync_from_preferences(&synced);
        prefs_changed || stack_changed
    }

    /// Single authoritative batch tab removal used by `ThreadArchived` and peer revocation (`R2-06`).
    pub fn remove_session_tabs_authoritative(&self, keys: &[String]) -> bool {
        if keys.is_empty() {
            return false;
        }
        let changed = update_ui_preferences_if_changed(|prefs| {
            let before = prefs.session_tabs.len();
            let active_removed = prefs
                .session_tab_active
                .as_deref()
                .is_some_and(|a| keys.iter().any(|k| k == a));
            let active_pos = prefs
                .session_tab_active
                .as_deref()
                .and_then(|a| prefs.session_tabs.iter().position(|k| k == a));
            prefs
                .session_tabs
                .retain(|k| !keys.iter().any(|rm| rm == k));
            if active_removed {
                let next = active_pos
                    .and_then(|pos| {
                        if pos < prefs.session_tabs.len() {
                            prefs.session_tabs.get(pos).cloned()
                        } else {
                            prefs.session_tabs.last().cloned()
                        }
                    })
                    .or_else(|| prefs.session_tabs.first().cloned());
                prefs.session_tab_active = next;
            }
            prefs.session_tabs.len() != before || active_removed
        });
        {
            let mut tabs = self.session_tabs.borrow_mut();
            tabs.closed_stack.retain(|k| !keys.iter().any(|rm| rm == k));
        }
        let synced = self.sync_preferences_from_authoritative();
        self.session_tabs
            .borrow_mut()
            .sync_from_preferences(&synced);
        changed
    }

    /// Records one per-event thread run-state transition without overwriting earlier transitions
    /// in the same batch, bounded to [`MAX_QUEUED_THREAD_TRANSITIONS`] (`Prep-A`, `P2-15`).
    pub fn record_thread_transition(&self, record: ThreadTransitionRecord) {
        let mut tr = self.transient.borrow_mut();
        tr.last_thread_transition = Some(record.clone());
        if tr.thread_transitions.len() >= MAX_QUEUED_THREAD_TRANSITIONS {
            let excess = tr.thread_transitions.len() + 1 - MAX_QUEUED_THREAD_TRANSITIONS;
            tr.thread_transitions.drain(..excess);
        }
        tr.thread_transitions.push(record);
    }

    /// Drains all queued per-event [`ThreadTransitionRecord`] items in FIFO order (`Prep-A`, `208`).
    pub fn drain_thread_transitions(&self) -> Vec<ThreadTransitionRecord> {
        std::mem::take(&mut self.transient.borrow_mut().thread_transitions)
    }

    /// Updates recovery target immediately if hook is free, or buffers into `pending_recovery_target`
    /// if `PumpDriver` is momentarily borrowed (`R2-05`). Also synchronously prunes any now-invalid
    /// ordinary navigation commands waiting in `pending_backpressure` (`R2-06`).
    pub fn notify_recovery_target(
        &self,
        local_thread: Option<String>,
        target_local_seq: Option<i64>,
        remote_thread: Option<(String, String, Option<String>)>,
    ) {
        let _ = crate::bridge::dispatch::prune_invalid_navigation_backpressure(self);
        *self.pending_recovery_target.borrow_mut() = Some(PendingRecoveryTarget {
            local_thread: local_thread.clone(),
            target_local_seq,
            remote_thread: remote_thread.clone(),
        });
        if let Some(hook) = self.recovery_target_hook.borrow().clone() {
            hook(local_thread, target_local_seq, remote_thread);
        }
    }

    /// Consumes any buffered pending recovery target queued while `PumpDriver` was borrowed (`R2-06`).
    pub fn take_pending_recovery_target(&self) -> Option<PendingRecoveryTarget> {
        self.pending_recovery_target.borrow_mut().take()
    }

    /// Explicitly finishes verification for an `ExpiredAwaitingVerification` pending creation,
    /// unlocking the single create slot while recording an unresolved remote disambiguation guard
    /// when a remote creation was manually released prior to receiving its reply or error (`R2-03`).
    pub fn finish_expired_pending_create_verification(&self) -> bool {
        crate::bridge::dispatch::finish_expired_pending_create_verification(self)
    }

    /// Explicitly acknowledges and clears queued unresolved expired remote creations for
    /// `(host_id, shared_workspace_id)` once the user confirms no orphaned creation remains in
    /// the sidebar (`R2-03`, `R3-1`).
    pub fn acknowledge_unresolved_remote_creates(
        &self,
        host_id: &str,
        shared_workspace_id: &str,
    ) -> usize {
        crate::bridge::dispatch::acknowledge_unresolved_remote_creates(
            self,
            host_id,
            shared_workspace_id,
        )
    }

    /// Marks `draft_key` as having unsaved/unconfirmed edits at `version` (`F2`/`F3`).
    pub fn mark_draft_dirty(&self, draft_key: String, version: u64) {
        let mut map = self.dirty_draft_owners.borrow_mut();
        let entry = map.entry(draft_key).or_insert(0);
        if version > *entry {
            *entry = version;
        }
    }

    /// Records a `CoreEvent::DraftSaved` acknowledgement and wakes matching exit waiters (`F2`/`F3`).
    pub fn record_draft_saved(&self, draft_key: &str, version: u64, applied: bool) {
        {
            let mut confirmed = self.confirmed_draft_versions.borrow_mut();
            let should_update = confirmed
                .get(draft_key)
                .is_none_or(|(prev_v, _)| version >= *prev_v);
            if should_update {
                confirmed.insert(draft_key.to_owned(), (version, applied));
            }
        }
        if applied {
            let mut dirty = self.dirty_draft_owners.borrow_mut();
            if dirty.get(draft_key).is_some_and(|v| *v <= version) {
                dirty.remove(draft_key);
            }
        }
        let mut waiters = self.draft_save_waiters.borrow_mut();
        let mut remaining = Vec::with_capacity(waiters.len());
        for waiter in waiters.drain(..) {
            if waiter.draft_key == draft_key && version >= waiter.target_version {
                let _ = waiter.tx.try_send(applied);
            } else {
                remaining.push(waiter);
            }
        }
        *waiters = remaining;
    }

    /// Registers a waiter notified when `CoreEvent::DraftSaved` arrives for `(draft_key, target_version)`.
    pub fn register_draft_save_waiter(
        &self,
        draft_key: String,
        target_version: u64,
    ) -> flume::Receiver<bool> {
        let (tx, rx) = flume::bounded(1);
        if let Some((confirmed_v, applied)) = self
            .confirmed_draft_versions
            .borrow()
            .get(&draft_key)
            .copied()
            && confirmed_v >= target_version
        {
            let _ = tx.try_send(applied);
            return rx;
        }
        self.draft_save_waiters.borrow_mut().push(DraftSaveWaiter {
            draft_key,
            target_version,
            tx,
        });
        rx
    }

    /// Marks `(origin, thread_id)` as requiring a transcript page reload because a streaming
    /// flush targeted a non-resident thread (`P1-3`).
    pub fn mark_thread_needs_page_reload(&self, origin: Origin, thread_id: String) -> bool {
        self.needs_page_reload
            .borrow_mut()
            .insert((origin, thread_id))
    }

    /// Clears any pending page-reload flag once the thread's authoritative page has been loaded.
    pub fn clear_thread_needs_page_reload(&self, origin: &Origin, thread_id: &str) -> bool {
        self.needs_page_reload
            .borrow_mut()
            .remove(&(origin.clone(), thread_id.to_owned()))
    }

    /// Schedules the one-shot Toast auto-expiry timer if registered (`F3`).
    pub fn schedule_toast_expiry(&self, id: u64, duration: Duration) {
        if let Some(hook) = self.toast_expiry_hook.borrow().clone() {
            hook(id, duration);
        }
    }

    /// Publishes row-level and domain-level dirty updates inside a single reactive `batch`.
    pub fn commit_dirty(&self, dirty: &DirtyFlags) {
        if dirty.is_empty() {
            return;
        }
        // Snapshot row keys for any rebuilt thread (including `viewing_archived_thread`, `F5`)
        // and resident thread set for eviction before entering the reactive batch.
        let (rebuilt, resident_set) = {
            let model = self.model.borrow();
            let rebuilt: Vec<(Origin, String, Vec<RowKey>)> = if dirty
                .thread_list_rebuilds
                .is_empty()
            {
                Vec::new()
            } else {
                dirty
                    .thread_list_rebuilds
                    .iter()
                    .map(|(origin, thread_id)| {
                        let keys = match origin {
                            Origin::Local => model
                                .threads
                                .iter()
                                .find(|t| t.id == *thread_id)
                                .or_else(|| {
                                    model
                                        .viewing_archived_thread
                                        .as_ref()
                                        .filter(|t| t.id == *thread_id)
                                })
                                .map(|t| {
                                    t.transcript
                                        .iter()
                                        .map(|item| {
                                            RowKey::local(thread_id.clone(), item.id().to_string())
                                        })
                                        .collect()
                                })
                                .unwrap_or_default(),
                            Origin::Remote { host } => model
                                .active_remote_thread
                                .as_ref()
                                .filter(|v| v.host_id == *host && v.summary.thread_id == *thread_id)
                                .map(|v| {
                                    v.thread
                                        .transcript
                                        .iter()
                                        .map(|item| {
                                            RowKey::remote(
                                                host.clone(),
                                                thread_id.clone(),
                                                item.id().to_string(),
                                            )
                                        })
                                        .collect()
                                })
                                .unwrap_or_default(),
                        };
                        (origin.clone(), thread_id.clone(), keys)
                    })
                    .collect()
            };

            let resident_set = dirty.evict_non_resident_rows.then(|| {
                let mut set = HashSet::new();
                for t in &model.threads {
                    if t.transcript_loaded || !t.transcript.is_empty() {
                        set.insert((Origin::Local, t.id.clone()));
                    }
                }
                if let Some(archived) = model.viewing_archived_thread.as_ref() {
                    set.insert((Origin::Local, archived.id.clone()));
                }
                if let Some(remote) = model.active_remote_thread.as_ref() {
                    set.insert((
                        Origin::Remote {
                            host: remote.host_id.clone(),
                        },
                        remote.summary.thread_id.clone(),
                    ));
                }
                set
            });
            (rebuilt, resident_set)
        };

        let active_next = if dirty.active_thread_changed {
            let model = self.model.borrow();
            Some(if let Some(remote) = model.active_remote_thread.as_ref() {
                ActiveThreadSignal::remote(remote.host_id.clone(), remote.summary.thread_id.clone())
            } else if let Some(tid) = model.active_thread_id.as_ref() {
                ActiveThreadSignal::local(tid.clone())
            } else {
                ActiveThreadSignal::default()
            })
        } else {
            None
        };

        batch(|| {
            {
                let mut rows = self.rows.borrow_mut();
                for (origin, thread_id) in &dirty.disposed_threads {
                    let _ = rows.dispose_thread(origin, thread_id);
                }
                if let Some(resident) = resident_set.as_ref() {
                    let _ = rows.evict_threads_not_in(resident);
                }
                for (origin, thread_id, keys) in rebuilt {
                    rows.sync_thread_keys(origin, thread_id, keys);
                }
                for (origin, thread_id) in &dirty.refresh_mounted_threads {
                    let _ = rows.bump_mounted_thread_rows(origin, thread_id);
                }
                for key in &dirty.row_content_bumps {
                    let _ = rows.bump_content(key);
                }
                for key in &dirty.row_meta_bumps {
                    let _ = rows.bump_meta(key);
                }
            }
            if let Some(next) = active_next {
                self.signals.active_thread.set(next);
            }
            self.signals.publish_dirty(dirty);
        });
    }

    /// Explicitly drops runtime hook closures, window refs, and tray senders to guarantee zero
    /// reference cycles on teardown (`F3`).
    pub fn clear_runtime_hooks(&self) {
        *self.pump_flush_hook.borrow_mut() = None;
        *self.backpressure_retry_hook.borrow_mut() = None;
        *self.restore_workbench_hook.borrow_mut() = None;
        *self.recovery_target_hook.borrow_mut() = None;
        *self.recovery_validator_hook.borrow_mut() = None;
        *self.recovery_accepted_hook.borrow_mut() = None;
        *self.recovery_backpressured_hook.borrow_mut() = None;
        *self.recovery_failure_hook.borrow_mut() = None;
        *self.recovery_active_reload_meta_hook.borrow_mut() = None;
        *self.read_resync_hook.borrow_mut() = None;
        *self.toast_expiry_hook.borrow_mut() = None;
        *self.quit_executor.borrow_mut() = None;
        *self.core_shutdown_runner.borrow_mut() = None;
        *self.tray_tx.borrow_mut() = None;
        *self.settings_window_ref.borrow_mut() = None;
        *self.composer_draft_bridge.borrow_mut() = None;
        self.draft_save_waiters.borrow_mut().clear();
        #[cfg(test)]
        {
            *self.command_sink.borrow_mut() = None;
        }
    }

    /// Releases all dynamic per-row owners on application root teardown.
    pub fn dispose_dynamic_rows(&self) {
        self.rows.borrow_mut().dispose_all();
    }
}

fn decrement_remote_open_count(
    map: &mut HashMap<(String, String), usize>,
    key: &(String, String),
) -> bool {
    let Some(count) = map.get_mut(key) else {
        return false;
    };
    if *count > 1 {
        *count -= 1;
    } else {
        map.remove(key);
    }
    true
}

/// Synchronizes pinned local/remote sets and open local session tabs into `WorkbenchStore` so
/// page-0 refreshes never evict hydrated cross-page roots (`F6`).
pub fn sync_model_retention_sets(model: &mut WorkbenchStore, prefs: &UiPreferences) {
    let mut pinned_local = BTreeSet::new();
    let mut pinned_remote = BTreeSet::new();
    for key in &prefs.pinned_threads {
        if let Some(local_id) = key.strip_prefix("local:") {
            if !local_id.is_empty() {
                pinned_local.insert(local_id.to_owned());
            }
        } else if let Some(rest) = key.strip_prefix("remote:")
            && let Some((host_id, thread_id)) = rest.split_once(':')
            && !host_id.is_empty()
            && !thread_id.is_empty()
        {
            pinned_remote.insert((host_id.to_owned(), thread_id.to_owned()));
        }
    }
    let mut tab_local = BTreeSet::new();
    for key in &prefs.session_tabs {
        if let Some(local_id) = key.strip_prefix("local:")
            && !local_id.is_empty()
        {
            tab_local.insert(local_id.to_owned());
        }
    }
    model.set_pinned_sidebar_thread_ids(pinned_local);
    model.set_pinned_remote_thread_keys(pinned_remote);
    model.set_session_tab_local_thread_ids(tab_local);
}
