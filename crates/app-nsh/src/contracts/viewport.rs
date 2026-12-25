//! Frozen platform viewport hooks, ghost-text presentation receipts, and render latency
//! telemetry ports (`WO-200 §3.1, §5.1, §6.4, §6.5`, `F8`).

use std::collections::HashMap;
use std::sync::{Arc, Mutex, OnceLock, RwLock};
use std::time::Instant;

use nsh_base::TableScrollContext;
use nsh_core::element::Scroll;

/// Customizer applied to Markdown table horizontal [`Scroll`] viewports (`WO-200 §5.1`).
///
/// `210` passes every table horizontal scroll through [`apply_table_viewport_hook`];
/// `216` registers the platform-native `horizontal_wheel(true)` wrapper without editing `210`.
pub type TableViewportHook = fn(Scroll) -> Scroll;

/// Context-preserving table viewport customizer retaining table identity (`block_key`) and
/// horizontal scroll handle (`scroll_ref`) across `207 -> 210 -> 216` (`Prep-C`).
pub type TableViewportContextHook = fn(Scroll, TableScrollContext) -> Scroll;

static TABLE_VIEWPORT_HOOK: OnceLock<RwLock<Option<TableViewportHook>>> = OnceLock::new();
static TABLE_VIEWPORT_CONTEXT_HOOK: OnceLock<RwLock<Option<TableViewportContextHook>>> =
    OnceLock::new();

fn table_viewport_hook_cell() -> &'static RwLock<Option<TableViewportHook>> {
    TABLE_VIEWPORT_HOOK.get_or_init(|| RwLock::new(None))
}

fn table_viewport_context_hook_cell() -> &'static RwLock<Option<TableViewportContextHook>> {
    TABLE_VIEWPORT_CONTEXT_HOOK.get_or_init(|| RwLock::new(None))
}

/// Registers (or clears) the platform table horizontal-wheel [`Scroll`] customizer (`216`).
pub fn set_table_viewport_hook(hook: Option<TableViewportHook>) {
    if let Ok(mut guard) = table_viewport_hook_cell().write() {
        *guard = hook;
    }
}

/// Registers (or clears) the context-preserving table viewport customizer (`Prep-C`, `216`).
pub fn set_table_viewport_context_hook(hook: Option<TableViewportContextHook>) {
    if let Ok(mut guard) = table_viewport_context_hook_cell().write() {
        *guard = hook;
    }
}

/// Applies the registered table viewport hook (or returns `scroll` unchanged before `216`).
pub fn apply_table_viewport_hook(scroll: Scroll) -> Scroll {
    let hook = table_viewport_hook_cell().read().ok().and_then(|g| *g);
    match hook {
        Some(customize) => customize(scroll),
        None => scroll,
    }
}

/// Applies the context-preserving table viewport hook when registered, falling back to
/// [`apply_table_viewport_hook`] without discarding [`TableScrollContext`] before delegation (`Prep-C`).
pub fn apply_table_viewport_hook_with_context(scroll: Scroll, ctx: TableScrollContext) -> Scroll {
    let ctx_hook = table_viewport_context_hook_cell()
        .read()
        .ok()
        .and_then(|g| *g);
    match ctx_hook {
        Some(customize) => customize(scroll, ctx),
        None => apply_table_viewport_hook(scroll),
    }
}

/// Immutable presentation key matching a single painted ghost-text prediction frame (`WO-200 §3.1`).
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct GhostPresentKey {
    pub owner: String,
    pub draft_rev: u64,
    pub round: u64,
    pub candidate_index: usize,
    pub selection_utf16: usize,
    pub layout_rev: u64,
}

/// Verified presentation receipt emitted only after a window frame containing `key` has genuinely
/// presented (`F8`: explicitly separates "candidate exists" from "actually presented").
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GhostPresentReceipt {
    pub key: GhostPresentKey,
    pub window_id: String,
    pub frame_id: u64,
    pub invalidation_generation: u64,
    pub presented_at: Instant,
}

/// State machine owned by `208` / verified by `202` / `216` enforcing that Tab NEVER accepts a
/// ghost prediction until a matching [`GhostPresentReceipt`] confirms actual presentation on the
/// expected active, unoccluded window with a strictly advancing `frame_id` (`F8`, `Prep-E`).
///
/// Note: Real compositor Present producer wiring remains verified in `208` / `202` / `216`; this
/// tracker only enforces the shared verification invariant once receipts arrive.
#[derive(Debug)]
pub struct GhostPresentTracker {
    expected_window_id: String,
    window_active: bool,
    window_occluded: bool,
    last_confirmed_frame_id: u64,
    /// Monotonic frame lower bound advanced on blur, occlusion, window switch, skipped/failed
    /// frames, and receipts rejected while inactive/occluded so pre-blur receipts can NEVER pass
    /// after refocus (`Prep-E`).
    frame_floor: u64,
    /// Monotonic invalidation generation incremented on blur, occlusion, or window switch (`Prep-E`).
    invalidation_generation: u64,
    pending_by_owner: HashMap<String, (GhostPresentKey, u64)>,
    presented_by_owner: HashMap<String, GhostPresentReceipt>,
}

impl Default for GhostPresentTracker {
    fn default() -> Self {
        Self::new("workbench")
    }
}

impl GhostPresentTracker {
    /// Creates a tracker pinned to `expected_window_id` (typically `"workbench"`).
    pub fn new(expected_window_id: impl Into<String>) -> Self {
        Self {
            expected_window_id: expected_window_id.into(),
            window_active: true,
            window_occluded: false,
            last_confirmed_frame_id: 0,
            frame_floor: 0,
            invalidation_generation: 0,
            pending_by_owner: HashMap::new(),
            presented_by_owner: HashMap::new(),
        }
    }

    /// Returns the monotonic invalidation generation incremented on blur/occlusion/window switch.
    pub const fn invalidation_generation(&self) -> u64 {
        self.invalidation_generation
    }

    /// Returns the minimum strictly valid `frame_id` required for the next confirmation (`Prep-E`).
    pub const fn min_valid_frame_id(&self) -> u64 {
        self.frame_floor.saturating_add(1)
    }

    fn invalidate_pending_and_presented(&mut self) {
        self.pending_by_owner.clear();
        self.presented_by_owner.clear();
        self.invalidation_generation = self.invalidation_generation.saturating_add(1);
        self.frame_floor = self.frame_floor.max(self.last_confirmed_frame_id);
    }

    /// Updates the expected workbench window ID, invalidating both pending and presented state
    /// and syncing the frame lower bound only when the window ID actually changes (`Prep-E`, `P2-04`).
    pub fn set_expected_window_id(&mut self, window_id: impl Into<String>) {
        let next = window_id.into();
        if self.expected_window_id != next {
            self.expected_window_id = next;
            self.invalidate_pending_and_presented();
        }
    }

    /// Updates window focus/active state; losing focus immediately invalidates BOTH pending and
    /// presented keys idempotently without drifting `frame_floor` on repeated blur calls (`Prep-E`, `P2-04`).
    pub fn set_window_active(&mut self, active: bool) {
        let was_active = self.window_active;
        self.window_active = active;
        if !active {
            if was_active {
                self.invalidate_pending_and_presented();
            } else {
                self.pending_by_owner.clear();
                self.presented_by_owner.clear();
            }
        }
    }

    /// Updates occlusion/minimized state; occluded windows invalidate BOTH pending and presented
    /// keys idempotently without drifting `frame_floor` on repeated calls (`Prep-E`, `P2-04`).
    pub fn set_window_occluded(&mut self, occluded: bool) {
        let was_occluded = self.window_occluded;
        self.window_occluded = occluded;
        if occluded {
            if !was_occluded {
                self.invalidate_pending_and_presented();
            } else {
                self.pending_by_owner.clear();
                self.presented_by_owner.clear();
            }
        }
    }

    /// Invalidates all pending and presented receipts when the workbench window blurs (`Prep-E`).
    pub fn invalidate_on_window_blur(&mut self) {
        self.set_window_active(false);
    }

    /// Records a skipped or failed frame so neither that frame nor any older frame can validate
    /// pending/prior ghost presentations (`Prep-E`).
    pub fn record_frame_skipped_or_failed(&mut self, frame_id: u64) {
        if frame_id > self.last_confirmed_frame_id {
            self.last_confirmed_frame_id = frame_id;
        }
        if frame_id > self.frame_floor {
            self.frame_floor = frame_id;
        }
        self.presented_by_owner.clear();
    }

    /// Registers a newly clipped ghost-text candidate as **pending** (not yet presented) bound to
    /// the current [`Self::invalidation_generation`].
    /// Any previous presentation receipt for the same owner is invalidated immediately.
    pub fn mark_candidate_pending(&mut self, key: GhostPresentKey) {
        let owner = key.owner.clone();
        self.presented_by_owner.remove(&owner);
        self.pending_by_owner
            .insert(owner, (key, self.invalidation_generation));
    }

    /// Confirms presentation strictly when:
    /// - the expected window is active and unoccluded,
    /// - `receipt.window_id` matches `expected_window_id`,
    /// - `receipt.frame_id` is non-zero and strictly greater than BOTH `last_confirmed_frame_id`
    ///   and `frame_floor`,
    /// - `receipt.invalidation_generation` matches BOTH the tracker's current
    ///   `invalidation_generation` AND the generation captured when the pending key was registered,
    /// - `receipt.key` matches the currently pending key for that owner (`Prep-E`).
    pub fn confirm_presented(&mut self, receipt: GhostPresentReceipt) -> bool {
        if !self.window_active || self.window_occluded {
            if receipt.window_id == self.expected_window_id && receipt.frame_id > self.frame_floor {
                self.frame_floor = receipt.frame_id;
            }
            return false;
        }
        if receipt.window_id != self.expected_window_id
            || receipt.frame_id == 0
            || receipt.frame_id <= self.last_confirmed_frame_id
            || receipt.frame_id <= self.frame_floor
            || receipt.invalidation_generation != self.invalidation_generation
        {
            return false;
        }
        let matches_pending = self.pending_by_owner.get(&receipt.key.owner).is_some_and(
            |(pending_key, pending_gen)| {
                pending_key == &receipt.key
                    && *pending_gen == self.invalidation_generation
                    && *pending_gen == receipt.invalidation_generation
            },
        );
        if matches_pending {
            self.last_confirmed_frame_id = receipt.frame_id;
            self.frame_floor = self.frame_floor.max(receipt.frame_id);
            self.presented_by_owner
                .insert(receipt.key.owner.clone(), receipt);
            true
        } else {
            false
        }
    }

    /// Returns `true` strictly when `key` has an active verified presentation receipt on the
    /// expected active, unoccluded window with a valid monotonic `frame_id` and current
    /// `invalidation_generation` (`F8`, `Prep-E`).
    pub fn is_presented(&self, key: &GhostPresentKey) -> bool {
        if !self.window_active || self.window_occluded {
            return false;
        }
        self.presented_by_owner.get(&key.owner).is_some_and(|r| {
            &r.key == key
                && r.window_id == self.expected_window_id
                && r.invalidation_generation == self.invalidation_generation
                && r.frame_id > 0
                && r.frame_id >= self.last_confirmed_frame_id
                && r.frame_id >= self.frame_floor
        })
    }

    /// Explicitly verifies `key` against a specific `window_id`, minimum `frame_id`, and current
    /// `invalidation_generation` (`Prep-E`).
    pub fn is_presented_for(
        &self,
        key: &GhostPresentKey,
        window_id: &str,
        min_frame_id: u64,
    ) -> bool {
        if !self.window_active || self.window_occluded || window_id != self.expected_window_id {
            return false;
        }
        self.presented_by_owner.get(&key.owner).is_some_and(|r| {
            &r.key == key
                && r.window_id == window_id
                && r.invalidation_generation == self.invalidation_generation
                && r.frame_id
                    >= min_frame_id
                        .max(self.last_confirmed_frame_id)
                        .max(self.frame_floor)
                && r.frame_id > 0
        })
    }

    /// Invalidates both pending and presented state for `owner` (called on edit, blur, IME, or Tab).
    pub fn invalidate_owner(&mut self, owner: &str) {
        self.pending_by_owner.remove(owner);
        self.presented_by_owner.remove(owner);
    }

    /// Clears all pending and presented ghost-text receipts.
    pub fn clear(&mut self) {
        self.pending_by_owner.clear();
        self.presented_by_owner.clear();
    }
}

/// Callback invoked once a frame containing a ghost-text overlay has genuinely presented (`WO-200 §3.1`).
pub type GhostPresentHook = fn(&GhostPresentKey);
/// Rich presentation receipt callback carrying window & frame identity (`F8`).
pub type GhostPresentReceiptHook = Arc<dyn Fn(&GhostPresentReceipt) + Send + Sync>;

static GHOST_PRESENT_HOOK: OnceLock<RwLock<Option<GhostPresentHook>>> = OnceLock::new();
static GHOST_PRESENT_RECEIPT_HOOK: OnceLock<RwLock<Option<GhostPresentReceiptHook>>> =
    OnceLock::new();

fn ghost_present_hook_cell() -> &'static RwLock<Option<GhostPresentHook>> {
    GHOST_PRESENT_HOOK.get_or_init(|| RwLock::new(None))
}

fn ghost_present_receipt_hook_cell() -> &'static RwLock<Option<GhostPresentReceiptHook>> {
    GHOST_PRESENT_RECEIPT_HOOK.get_or_init(|| RwLock::new(None))
}

/// Registers the lightweight ghost-text presentation observer (`208` / `202` / `216`).
pub fn set_ghost_present_hook(hook: Option<GhostPresentHook>) {
    if let Ok(mut guard) = ghost_present_hook_cell().write() {
        *guard = hook;
    }
}

/// Registers the full [`GhostPresentReceipt`] observer (`208` / `216`).
pub fn set_ghost_present_receipt_hook(hook: Option<GhostPresentReceiptHook>) {
    if let Ok(mut guard) = ghost_present_receipt_hook_cell().write() {
        *guard = hook;
    }
}

/// Notifies the registered ghost-text observer that `key` was actually presented on screen.
pub fn ghost_presented(key: &GhostPresentKey) {
    let hook = ghost_present_hook_cell().read().ok().and_then(|g| *g);
    if let Some(callback) = hook {
        callback(key);
    }
}

/// Notifies both receipt and key observers that a window frame genuinely presented `receipt.key`.
pub fn ghost_presented_receipt(receipt: &GhostPresentReceipt) {
    let receipt_hook = ghost_present_receipt_hook_cell()
        .read()
        .ok()
        .and_then(|g| g.clone());
    if let Some(cb) = receipt_hook {
        cb(receipt);
    }
    ghost_presented(&receipt.key);
}

/// Distinguishes which flush path produced a [`RenderLatencySample`] (`F8`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum LatencyFlushKind {
    /// Normal coalesced flush triggered by byte/time threshold inside `push_delta`.
    #[default]
    Coalesced,
    /// Forced boundary flush before a non-delta event, scope switch, lag, or shutdown.
    Boundary,
    /// Silent-tail 16 ms timer flush (`poll_tail_flush`).
    TailTimer,
}

/// Presentation lifecycle status for a [`RenderLatencySample`] (`R2-07`).
///
/// Note: Real compositor Present producers remain verified in `208` / `216` / `217`; this enum
/// freezes content-bound visibility semantics so one window frame can never endorse hidden
/// sessions, unmounted rows, skipped frames, or failed frames.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum LatencyPresentState {
    #[default]
    Unshown,
    Skipped,
    Failed,
    Presented,
}

/// Content identity carried by each [`RenderLatencySample`] (`R2-07`).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct LatencyContentKey {
    pub host_id: Option<String>,
    pub thread_id: String,
    pub item_id: Option<String>,
}

/// Visible content scope actually painted in one presented window frame (`R2-07`).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct VisibleContentScope {
    pub host_id: Option<String>,
    pub thread_id: String,
    /// When non-empty, restricts signing strictly to rows actually visible/painted in the frame.
    pub visible_item_ids: Vec<String>,
}

impl VisibleContentScope {
    pub fn local(thread_id: impl Into<String>) -> Self {
        Self {
            host_id: None,
            thread_id: thread_id.into(),
            visible_item_ids: Vec::new(),
        }
    }

    pub fn remote(host_id: impl Into<String>, thread_id: impl Into<String>) -> Self {
        Self {
            host_id: Some(host_id.into()),
            thread_id: thread_id.into(),
            visible_item_ids: Vec::new(),
        }
    }

    pub fn with_visible_items(mut self, items: Vec<String>) -> Self {
        self.visible_item_ids = items;
        self
    }

    /// Returns `true` strictly when `content` belongs to this painted visible scope.
    ///
    /// Zero-visible-row guard: an empty `visible_item_ids` NEVER matches or signs an entire
    /// thread — callers MUST supply the non-empty row IDs actually painted in this frame.
    pub fn matches(&self, content: &LatencyContentKey) -> bool {
        if content.host_id != self.host_id || content.thread_id != self.thread_id {
            return false;
        }
        if self.visible_item_ids.is_empty() {
            return false;
        }
        content
            .item_id
            .as_ref()
            .is_some_and(|id| self.visible_item_ids.iter().any(|v| v == id))
    }
}

/// Optional replay-producer lookup returning the genuine enqueue timestamp for `seq` (`R2-07`).
pub type ReplayEnqueueTimeLookup = Arc<dyn Fn(u64) -> Option<Instant> + Send + Sync>;

static REPLAY_ENQUEUE_LOOKUP: OnceLock<RwLock<Option<ReplayEnqueueTimeLookup>>> = OnceLock::new();

fn replay_enqueue_lookup_cell() -> &'static RwLock<Option<ReplayEnqueueTimeLookup>> {
    REPLAY_ENQUEUE_LOOKUP.get_or_init(|| RwLock::new(None))
}

/// Installs (or clears) a replay-producer enqueue-time lookup by `seq` (`R2-07`).
///
/// In normal live runtime this stays `None`, keeping `RenderLatencySample::enqueued_at == None`
/// instead of fabricating `enqueued_at = received_at`.
pub fn set_replay_enqueue_time_lookup(lookup: Option<ReplayEnqueueTimeLookup>) {
    if let Ok(mut guard) = replay_enqueue_lookup_cell().write() {
        *guard = lookup;
    }
}

/// Queries the registered replay enqueue-time lookup for `seq` (returns `None` when unknown).
pub fn lookup_replay_enqueued_at(seq: u64) -> Option<Instant> {
    let lookup = replay_enqueue_lookup_cell()
        .read()
        .ok()
        .and_then(|g| g.clone());
    lookup.and_then(|f| f(seq))
}

/// Timestamped render-cadence / delta-to-paint latency sample consumed by `217` benchmarks
/// without mutating `205`'s event pump (`WO-200 §6.4`, `F8`, `R2-07`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RenderLatencySample {
    /// Earliest sequence number covered by this committed flush (`min_seq`).
    pub min_seq: u64,
    /// Latest sequence number covered by this committed flush (`max_seq`).
    pub seq: u64,
    /// Exact time the earliest frame in this flush segment was dequeued from the subscription.
    pub received_at: Instant,
    /// True producer enqueue timestamp supplied by replay harness (`None` when unknown at runtime;
    /// NEVER fabricated from `received_at`, `R2-07`).
    pub enqueued_at: Option<Instant>,
    /// Moment the flush finished reducing into `WorkbenchStore`.
    pub reduced_at: Instant,
    /// Moment the target window actually presented a frame containing this visible content.
    pub presented_at: Option<Instant>,
    /// Explicit presentation status distinguishing `Unshown` / `Skipped` / `Failed` / `Presented`.
    pub present_state: LatencyPresentState,
    /// Target window ID (`"workbench"` by default; prevents `"settings"` frames from signing).
    pub window_id: &'static str,
    /// Content ownership binding (`host_id`, `thread_id`, `item_id`) preventing hidden-session
    /// or unmounted-row backfill (`R2-07`).
    pub content: LatencyContentKey,
    /// Number of raw streaming chunks merged into this flush.
    pub merged_chunks: usize,
    /// Flush origin path (normal coalesced, boundary forced flush, or silent tail timer).
    pub flush_kind: LatencyFlushKind,
}

/// Streaming aggregate summary retained even when the bounded ring buffer evicts older samples (`F8`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct RenderLatencySummary {
    pub total_recorded: u64,
    pub dropped_samples: u64,
    pub coalesced_count: u64,
    pub boundary_count: u64,
    pub tail_timer_count: u64,
    pub presented_count: u64,
    pub skipped_count: u64,
    pub failed_count: u64,
    pub unpresented_buffered: usize,
    pub max_reduce_us: u64,
    pub max_present_us: u64,
}

/// Optional streaming sink invoked on every recorded or presented sample so `217` long runs can
/// export every sample without ring-buffer truncation (`F8`).
pub type RenderLatencySink = Arc<dyn Fn(RenderLatencySample) + Send + Sync>;

const MAX_LATENCY_SAMPLES: usize = 2048;

#[derive(Default)]
struct LatencyTelemetryState {
    samples: Vec<RenderLatencySample>,
    summary: RenderLatencySummary,
    sink: Option<RenderLatencySink>,
}

static LATENCY_STATE: OnceLock<Mutex<LatencyTelemetryState>> = OnceLock::new();

#[cfg(test)]
static GLOBAL_LATENCY_TEST_LOCK: Mutex<()> = Mutex::new(());

/// Serializes unit tests that touch process-global latency telemetry (`LATENCY_STATE`,
/// `REPLAY_ENQUEUE_LOOKUP`) or viewport/ghost hooks (`TABLE_VIEWPORT_*_HOOK`,
/// `GHOST_PRESENT_*_HOOK`), including `PumpDriver` tests that flush streaming deltas into
/// [`record_render_latency`].
///
/// Lock-order invariant: any test that also holds `test_preferences_lock()` / `PrefsTestGuard`
/// MUST acquire it BEFORE calling `test_latency_telemetry_lock()`.
#[cfg(test)]
pub(crate) fn test_latency_telemetry_lock() -> std::sync::MutexGuard<'static, ()> {
    GLOBAL_LATENCY_TEST_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner())
}

fn latency_state_cell() -> &'static Mutex<LatencyTelemetryState> {
    LATENCY_STATE.get_or_init(|| Mutex::new(LatencyTelemetryState::default()))
}

/// Installs or clears a streaming sink receiving every [`RenderLatencySample`] for `217` export.
pub fn set_render_latency_sink(sink: Option<RenderLatencySink>) {
    if let Ok(mut state) = latency_state_cell().lock() {
        state.sink = sink;
    }
}

/// Appends a bounded latency telemetry sample and updates streaming aggregates (`217`, `F8`).
pub fn record_render_latency(sample: RenderLatencySample) {
    let sink = {
        let Ok(mut state) = latency_state_cell().lock() else {
            return;
        };
        state.summary.total_recorded = state.summary.total_recorded.saturating_add(1);
        match sample.flush_kind {
            LatencyFlushKind::Coalesced => {
                state.summary.coalesced_count = state.summary.coalesced_count.saturating_add(1);
            }
            LatencyFlushKind::Boundary => {
                state.summary.boundary_count = state.summary.boundary_count.saturating_add(1);
            }
            LatencyFlushKind::TailTimer => {
                state.summary.tail_timer_count = state.summary.tail_timer_count.saturating_add(1);
            }
        }
        let reduce_us = sample
            .reduced_at
            .saturating_duration_since(sample.received_at)
            .as_micros() as u64;
        if reduce_us > state.summary.max_reduce_us {
            state.summary.max_reduce_us = reduce_us;
        }
        if state.samples.len() >= MAX_LATENCY_SAMPLES {
            let drain_count = state.samples.len() - MAX_LATENCY_SAMPLES + 1;
            state.samples.drain(0..drain_count);
            state.summary.dropped_samples = state
                .summary
                .dropped_samples
                .saturating_add(drain_count as u64);
        }
        state.samples.push(sample.clone());
        state.summary.unpresented_buffered = state
            .samples
            .iter()
            .filter(|s| s.present_state == LatencyPresentState::Unshown)
            .count();
        state.sink.clone()
    };
    if let Some(cb) = sink {
        cb(sample);
    }
}

fn mark_render_latency_frame_outcome_matching<F>(
    window_id: &str,
    through_seq: u64,
    outcome: LatencyPresentState,
    at: Option<Instant>,
    mut content_matches: F,
) -> usize
where
    F: FnMut(&LatencyContentKey) -> bool,
{
    if outcome == LatencyPresentState::Unshown {
        return 0;
    }
    let (updated, completed, sink) = {
        let Ok(mut state) = latency_state_cell().lock() else {
            return 0;
        };
        let state = &mut *state;
        let samples = &mut state.samples;
        let summary = &mut state.summary;
        let has_sink = state.sink.is_some();
        let mut updated = 0usize;
        let mut completed = Vec::new();
        for sample in samples.iter_mut() {
            if sample.present_state == LatencyPresentState::Unshown
                && sample.window_id == window_id
                && sample.seq <= through_seq
                && content_matches(&sample.content)
            {
                sample.present_state = outcome;
                match outcome {
                    LatencyPresentState::Presented => {
                        let ts = at.unwrap_or_else(Instant::now);
                        sample.presented_at = Some(ts);
                        let present_us =
                            ts.saturating_duration_since(sample.received_at).as_micros() as u64;
                        if present_us > summary.max_present_us {
                            summary.max_present_us = present_us;
                        }
                        summary.presented_count = summary.presented_count.saturating_add(1);
                    }
                    LatencyPresentState::Skipped => {
                        summary.skipped_count = summary.skipped_count.saturating_add(1);
                    }
                    LatencyPresentState::Failed => {
                        summary.failed_count = summary.failed_count.saturating_add(1);
                    }
                    LatencyPresentState::Unshown => unreachable!(),
                }
                updated += 1;
                if has_sink {
                    completed.push(sample.clone());
                }
            }
        }
        summary.unpresented_buffered = samples
            .iter()
            .filter(|s| s.present_state == LatencyPresentState::Unshown)
            .count();
        (updated, completed, state.sink.clone())
    };
    if let Some(cb) = sink {
        for sample in completed {
            cb(sample);
        }
    }
    updated
}

/// Records an explicit frame outcome (`Presented`, `Skipped`, or `Failed`) strictly for unshown
/// samples matching `window_id`, `visible_scope`, and `sample.seq <= through_seq` (`R2-07`).
///
/// Guarantees one window frame NEVER signs hidden sessions or unmounted/non-visible rows.
pub fn mark_render_latency_frame_outcome_for_scope(
    window_id: &str,
    visible_scope: &VisibleContentScope,
    through_seq: u64,
    outcome: LatencyPresentState,
    at: Option<Instant>,
) -> usize {
    mark_render_latency_frame_outcome_matching(window_id, through_seq, outcome, at, |content| {
        visible_scope.matches(content)
    })
}

/// Backfills `presented_at` & `LatencyPresentState::Presented` strictly for unshown samples
/// matching `window_id`, `visible_scope`, and `sample.seq <= through_seq` (`R2-07`).
pub fn mark_render_latency_presented_for_scope(
    window_id: &str,
    visible_scope: &VisibleContentScope,
    through_seq: u64,
    presented_at: Instant,
) -> usize {
    mark_render_latency_frame_outcome_for_scope(
        window_id,
        visible_scope,
        through_seq,
        LatencyPresentState::Presented,
        Some(presented_at),
    )
}

/// Backfills `presented_at` strictly for explicitly unscoped window-level samples
/// (`host_id.is_none() && thread_id.is_empty() && item_id.is_none()`) targeting `window_id` with
/// `sample.seq <= through_seq`.
///
/// Thread-bound samples MUST be signed via [`mark_render_latency_presented_for_scope`] with a
/// non-empty `visible_item_ids` set so one window frame never blindly endorses hidden sessions or
/// unmounted rows (`R2-07`).
pub fn mark_render_latency_presented_for_window(
    window_id: &str,
    through_seq: u64,
    presented_at: Instant,
) -> usize {
    mark_render_latency_frame_outcome_matching(
        window_id,
        through_seq,
        LatencyPresentState::Presented,
        Some(presented_at),
        |content| {
            content.host_id.is_none() && content.thread_id.is_empty() && content.item_id.is_none()
        },
    )
}

/// Backfills `presented_at` for `"workbench"` window samples with `sample.seq <= through_seq`.
pub fn mark_render_latency_presented(through_seq: u64, presented_at: Instant) -> usize {
    mark_render_latency_presented_for_window("workbench", through_seq, presented_at)
}

/// Returns a snapshot of streaming latency aggregates including dropped/unpresented counts (`217`).
pub fn render_latency_summary() -> RenderLatencySummary {
    latency_state_cell()
        .lock()
        .map(|state| state.summary)
        .unwrap_or_default()
}

/// Drains all buffered latency samples for benchmark reporting (`217`).
pub fn take_render_latency_samples() -> Vec<RenderLatencySample> {
    latency_state_cell()
        .lock()
        .map(|mut state| {
            state.summary.unpresented_buffered = 0;
            std::mem::take(&mut state.samples)
        })
        .unwrap_or_default()
}

/// Resets buffered samples and streaming summary counters (used between `217` benchmark runs).
pub fn reset_render_latency_telemetry() {
    if let Ok(mut state) = latency_state_cell().lock() {
        state.samples.clear();
        state.summary = RenderLatencySummary::default();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ghost_present_tracker_separates_pending_candidate_from_presented_receipt() {
        let mut tracker = GhostPresentTracker::default();
        let key = GhostPresentKey {
            owner: "thr-1".to_owned(),
            draft_rev: 3,
            round: 1,
            candidate_index: 0,
            selection_utf16: 12,
            layout_rev: 2,
        };
        tracker.mark_candidate_pending(key.clone());
        assert!(
            !tracker.is_presented(&key),
            "pending candidate must NOT steal Tab before presentation receipt"
        );

        let gen0 = tracker.invalidation_generation();
        let wrong_round = GhostPresentReceipt {
            key: GhostPresentKey {
                round: 99,
                ..key.clone()
            },
            window_id: "workbench".to_owned(),
            frame_id: 1,
            invalidation_generation: gen0,
            presented_at: Instant::now(),
        };
        assert!(!tracker.confirm_presented(wrong_round));
        assert!(!tracker.is_presented(&key));

        let valid = GhostPresentReceipt {
            key: key.clone(),
            window_id: "workbench".to_owned(),
            frame_id: 2,
            invalidation_generation: gen0,
            presented_at: Instant::now(),
        };
        assert!(tracker.confirm_presented(valid));
        assert!(tracker.is_presented(&key));
        assert!(tracker.is_presented_for(&key, "workbench", 2));
        assert!(!tracker.is_presented_for(&key, "settings", 2));

        // Prep-E: wrong window_id, non-increasing frame_id, blur, occlusion, and skipped/failed
        // frames MUST invalidate or reject presentation confirmation.
        let wrong_win = GhostPresentReceipt {
            key: key.clone(),
            window_id: "settings".to_owned(),
            frame_id: 3,
            invalidation_generation: gen0,
            presented_at: Instant::now(),
        };
        assert!(!tracker.confirm_presented(wrong_win));

        let stale_frame = GhostPresentReceipt {
            key: key.clone(),
            window_id: "workbench".to_owned(),
            frame_id: 2,
            invalidation_generation: gen0,
            presented_at: Instant::now(),
        };
        assert!(!tracker.confirm_presented(stale_frame));

        tracker.invalidate_on_window_blur();
        assert!(!tracker.is_presented(&key));
        assert!(!tracker.confirm_presented(GhostPresentReceipt {
            key: key.clone(),
            window_id: "workbench".to_owned(),
            frame_id: 4,
            invalidation_generation: gen0,
            presented_at: Instant::now(),
        }));

        // Prep-E: refocusing without re-registering MUST still reject pre-blur receipts!
        tracker.set_window_active(true);
        assert!(!tracker.confirm_presented(GhostPresentReceipt {
            key: key.clone(),
            window_id: "workbench".to_owned(),
            frame_id: 5,
            invalidation_generation: gen0,
            presented_at: Instant::now(),
        }));
        assert!(!tracker.is_presented_for(&key, "workbench", 1));

        let key_after_blur = GhostPresentKey {
            layout_rev: key.layout_rev + 1,
            ..key.clone()
        };
        tracker.mark_candidate_pending(key_after_blur.clone());
        let gen_after_blur = tracker.invalidation_generation();
        tracker.set_window_occluded(true);
        assert!(!tracker.confirm_presented(GhostPresentReceipt {
            key: key_after_blur.clone(),
            window_id: "workbench".to_owned(),
            frame_id: 6,
            invalidation_generation: gen_after_blur,
            presented_at: Instant::now(),
        }));
        tracker.set_window_occluded(false);
        // Pre-occlusion pending key was invalidated -> receipt must be rejected until re-registered.
        assert!(!tracker.confirm_presented(GhostPresentReceipt {
            key: key_after_blur.clone(),
            window_id: "workbench".to_owned(),
            frame_id: 7,
            invalidation_generation: gen_after_blur,
            presented_at: Instant::now(),
        }));

        let key_after_occlude = GhostPresentKey {
            layout_rev: key_after_blur.layout_rev + 1,
            ..key_after_blur.clone()
        };
        tracker.mark_candidate_pending(key_after_occlude.clone());
        let gen_after_occlude = tracker.invalidation_generation();
        let next_valid_frame = tracker.min_valid_frame_id();
        assert!(tracker.confirm_presented(GhostPresentReceipt {
            key: key_after_occlude.clone(),
            window_id: "workbench".to_owned(),
            frame_id: next_valid_frame,
            invalidation_generation: gen_after_occlude,
            presented_at: Instant::now(),
        }));
        assert!(tracker.is_presented(&key_after_occlude));

        let skipped_frame = next_valid_frame + 1;
        tracker.record_frame_skipped_or_failed(skipped_frame);
        assert!(!tracker.is_presented(&key_after_occlude));
        assert!(!tracker.confirm_presented(GhostPresentReceipt {
            key: key_after_occlude.clone(),
            window_id: "workbench".to_owned(),
            frame_id: skipped_frame,
            invalidation_generation: gen_after_occlude,
            presented_at: Instant::now(),
        }));

        tracker.invalidate_owner("thr-1");
        assert!(!tracker.is_presented(&key_after_occlude));
    }

    #[test]
    fn latency_presented_backfill_scopes_strictly_by_window_id_and_visible_content() {
        let _latency_guard = test_latency_telemetry_lock();
        reset_render_latency_telemetry();
        let t0 = Instant::now();
        record_render_latency(RenderLatencySample {
            min_seq: 1,
            seq: 5,
            received_at: t0,
            enqueued_at: None,
            reduced_at: t0,
            presented_at: None,
            present_state: LatencyPresentState::Unshown,
            window_id: "workbench",
            content: LatencyContentKey::default(),
            merged_chunks: 4,
            flush_kind: LatencyFlushKind::TailTimer,
        });
        assert_eq!(
            mark_render_latency_presented_for_window("settings", 10, Instant::now()),
            0,
            "settings window frame must never sign workbench latency samples"
        );
        assert_eq!(
            mark_render_latency_presented_for_window("workbench", 5, Instant::now()),
            1
        );
        let summary = render_latency_summary();
        assert_eq!(summary.tail_timer_count, 1);
        assert_eq!(summary.presented_count, 1);
        assert_eq!(summary.unpresented_buffered, 0);
        let _ = take_render_latency_samples();
    }
}
