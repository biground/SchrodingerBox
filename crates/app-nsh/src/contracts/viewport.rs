//! Frozen platform viewport hooks, ghost-text presentation receipts, and render latency
//! telemetry ports (`WO-200 §3.1, §5.1, §6.4, §6.5`).

use std::sync::{Mutex, OnceLock, RwLock};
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

/// Callback invoked once a frame containing a ghost-text overlay has genuinely presented (`WO-200 §3.1`).
pub type GhostPresentHook = fn(&GhostPresentKey);

static GHOST_PRESENT_HOOK: OnceLock<RwLock<Option<GhostPresentHook>>> = OnceLock::new();

fn ghost_present_hook_cell() -> &'static RwLock<Option<GhostPresentHook>> {
    GHOST_PRESENT_HOOK.get_or_init(|| RwLock::new(None))
}

/// Registers the ghost-text presentation receipt observer (`208` / `202` / `216`).
pub fn set_ghost_present_hook(hook: Option<GhostPresentHook>) {
    if let Ok(mut guard) = ghost_present_hook_cell().write() {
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

/// Timestamped render-cadence / delta-to-paint latency sample consumed by `217` benchmarks
/// without mutating `205`'s event pump (`WO-200 §6.4`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RenderLatencySample {
    pub seq: u64,
    pub enqueued_at: Instant,
    pub reduced_at: Instant,
    pub presented_at: Option<Instant>,
    pub merged_chunks: usize,
}

const MAX_LATENCY_SAMPLES: usize = 2048;

static LATENCY_SAMPLES: OnceLock<Mutex<Vec<RenderLatencySample>>> = OnceLock::new();

fn latency_samples_cell() -> &'static Mutex<Vec<RenderLatencySample>> {
    LATENCY_SAMPLES.get_or_init(|| Mutex::new(Vec::new()))
}

/// Appends a bounded latency telemetry sample for `217` replay benchmarks.
pub fn record_render_latency(sample: RenderLatencySample) {
    if let Ok(mut samples) = latency_samples_cell().lock() {
        if samples.len() >= MAX_LATENCY_SAMPLES {
            let drain_count = samples.len() - MAX_LATENCY_SAMPLES + 1;
            samples.drain(0..drain_count);
        }
        samples.push(sample);
    }
}

/// Backfills `presented_at` for all unpresented samples with `sample.seq <= through_seq`
/// so `217` benchmarks can measure real enqueue-to-present p95/p99 without editing the pump.
pub fn mark_render_latency_presented(through_seq: u64, presented_at: Instant) -> usize {
    let Ok(mut samples) = latency_samples_cell().lock() else {
        return 0;
    };
    let mut updated = 0usize;
    for sample in samples.iter_mut() {
        if sample.presented_at.is_none() && sample.seq <= through_seq {
            sample.presented_at = Some(presented_at);
            updated += 1;
        }
    }
    updated
}

/// Drains all recorded latency samples for benchmark reporting (`217`).
pub fn take_render_latency_samples() -> Vec<RenderLatencySample> {
    latency_samples_cell()
        .lock()
        .map(|mut samples| std::mem::take(&mut *samples))
        .unwrap_or_default()
}
