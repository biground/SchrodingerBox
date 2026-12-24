//! Frozen platform viewport hooks, ghost-text presentation receipts, and render latency
//! telemetry ports (`WO-200 §3.1, §5.1, §6.4, §6.5`, `F8`).

use std::collections::HashMap;
use std::sync::{Arc, Mutex, OnceLock, RwLock};
use std::time::Instant;

use nsh_core::element::Scroll;

/// Customizer applied to Markdown table horizontal [`Scroll`] viewports (`WO-200 §5.1`).
///
/// `210` passes every table horizontal scroll through [`apply_table_viewport_hook`];
/// `216` registers the platform-native `horizontal_wheel(true)` wrapper without editing `210`.
pub type TableViewportHook = fn(Scroll) -> Scroll;

static TABLE_VIEWPORT_HOOK: OnceLock<RwLock<Option<TableViewportHook>>> = OnceLock::new();

fn table_viewport_hook_cell() -> &'static RwLock<Option<TableViewportHook>> {
    TABLE_VIEWPORT_HOOK.get_or_init(|| RwLock::new(None))
}

/// Registers (or clears) the platform table horizontal-wheel [`Scroll`] customizer (`216`).
pub fn set_table_viewport_hook(hook: Option<TableViewportHook>) {
    if let Ok(mut guard) = table_viewport_hook_cell().write() {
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
    pub presented_at: Instant,
}

/// State machine owned by `208` / verified by `216` enforcing that Tab NEVER accepts a ghost
/// prediction until a matching [`GhostPresentReceipt`] confirms actual presentation (`F8`).
#[derive(Debug, Default)]
pub struct GhostPresentTracker {
    pending_by_owner: HashMap<String, GhostPresentKey>,
    presented_by_owner: HashMap<String, GhostPresentReceipt>,
}

impl GhostPresentTracker {
    /// Registers a newly clipped ghost-text candidate as **pending** (not yet presented).
    /// Any previous presentation receipt for the same owner is invalidated immediately.
    pub fn mark_candidate_pending(&mut self, key: GhostPresentKey) {
        let owner = key.owner.clone();
        self.presented_by_owner.remove(&owner);
        self.pending_by_owner.insert(owner, key);
    }

    /// Confirms presentation only if `receipt.key` matches the currently pending key for that owner.
    pub fn confirm_presented(&mut self, receipt: GhostPresentReceipt) -> bool {
        let matches_pending = self
            .pending_by_owner
            .get(&receipt.key.owner)
            .is_some_and(|pending| pending == &receipt.key);
        if matches_pending {
            self.presented_by_owner
                .insert(receipt.key.owner.clone(), receipt);
            true
        } else {
            false
        }
    }

    /// Returns `true` strictly when `key` has an active verified presentation receipt (`F8`).
    pub fn is_presented(&self, key: &GhostPresentKey) -> bool {
        self.presented_by_owner
            .get(&key.owner)
            .is_some_and(|receipt| &receipt.key == key)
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

/// Timestamped render-cadence / delta-to-paint latency sample consumed by `217` benchmarks
/// without mutating `205`'s event pump (`WO-200 §6.4`, `F8`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RenderLatencySample {
    /// Earliest sequence number covered by this committed flush (`min_seq`).
    pub min_seq: u64,
    /// Latest sequence number covered by this committed flush (`max_seq`).
    pub seq: u64,
    /// Earliest time the first frame in this flush was received by the UI pump.
    pub received_at: Instant,
    /// Alias preserved for compatibility with producer-supplied enqueue timestamps (`>= received_at`
    /// when measured only on pump receive).
    pub enqueued_at: Instant,
    /// Moment the flush finished reducing into `WorkbenchStore`.
    pub reduced_at: Instant,
    /// Moment the target window actually presented a frame containing `seq`.
    pub presented_at: Option<Instant>,
    /// Target window ID (`"workbench"` by default; prevents `"settings"` frames from signing).
    pub window_id: &'static str,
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
        state.samples.push(sample);
        state.summary.unpresented_buffered = state
            .samples
            .iter()
            .filter(|s| s.presented_at.is_none())
            .count();
        state.sink.clone()
    };
    if let Some(cb) = sink {
        cb(sample);
    }
}

/// Backfills `presented_at` strictly for unpresented samples targeting `window_id` with
/// `sample.seq <= through_seq` (`F8`: prevents Settings or stale frames from signing workbench).
pub fn mark_render_latency_presented_for_window(
    window_id: &str,
    through_seq: u64,
    presented_at: Instant,
) -> usize {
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
            if sample.presented_at.is_none()
                && sample.window_id == window_id
                && sample.seq <= through_seq
            {
                sample.presented_at = Some(presented_at);
                let present_us = presented_at
                    .saturating_duration_since(sample.received_at)
                    .as_micros() as u64;
                if present_us > summary.max_present_us {
                    summary.max_present_us = present_us;
                }
                summary.presented_count = summary.presented_count.saturating_add(1);
                updated += 1;
                if has_sink {
                    completed.push(*sample);
                }
            }
        }
        summary.unpresented_buffered = samples.iter().filter(|s| s.presented_at.is_none()).count();
        (updated, completed, state.sink.clone())
    };
    if let Some(cb) = sink {
        for sample in completed {
            cb(sample);
        }
    }
    updated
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

        let wrong_round = GhostPresentReceipt {
            key: GhostPresentKey {
                round: 99,
                ..key.clone()
            },
            window_id: "workbench".to_owned(),
            frame_id: 1,
            presented_at: Instant::now(),
        };
        assert!(!tracker.confirm_presented(wrong_round));
        assert!(!tracker.is_presented(&key));

        let valid = GhostPresentReceipt {
            key: key.clone(),
            window_id: "workbench".to_owned(),
            frame_id: 2,
            presented_at: Instant::now(),
        };
        assert!(tracker.confirm_presented(valid));
        assert!(tracker.is_presented(&key));

        tracker.invalidate_owner("thr-1");
        assert!(!tracker.is_presented(&key));
    }

    #[test]
    fn latency_presented_backfill_scopes_strictly_by_window_id() {
        reset_render_latency_telemetry();
        let t0 = Instant::now();
        record_render_latency(RenderLatencySample {
            min_seq: 1,
            seq: 5,
            received_at: t0,
            enqueued_at: t0,
            reduced_at: t0,
            presented_at: None,
            window_id: "workbench",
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
