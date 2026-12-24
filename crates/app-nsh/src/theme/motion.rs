//! Curated Endfield-inspired finite precision motion primitives (`V4-10`..`V4-13`)
//! and Scheme B4 Directional Scan running indicator (`WO-061` / `WO-062`).
//!
//! All animations obey four hard invariants:
//! 1. Finite bounded duration (<= 360ms / 140ms / 180-220ms critically-damped / 180ms / 200ms).
//! 2. Immediately interruptible and released upon completion (zero idle repaint loops).
//! 3. `reduce_motion == true` settles every channel in 0ms without requesting frames.
//! 4. Directly compatible with NSH native `Spring`, `Timing`, and `Easing::Bezier`.

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use nsh_core::animation::Easing;
use nsh_core::color::Hsla;
use nsh_core::element::{Spring, Timing};
use nsh_core::prelude::*;

use super::tokens::NshTheme;

/// `V4-10`: Cold-start empty-state precision ignition total duration (320-360ms, <= 360ms).
pub const COLD_START_IGNITION_DURATION: Duration = Duration::from_millis(350);
/// `V4-11`: Send & Approve primary button bottom-edge sweep duration (exact 140ms).
pub const CORE_BUTTON_SWEEP_DURATION: Duration = Duration::from_millis(140);
/// `V4-12`: Critically-damped spring response for 3-tab inspector & 6-page settings nav (180-220ms).
pub const CRITICALLY_DAMPED_SPRING_RESPONSE: Duration = Duration::from_millis(200);
/// `V4-12`: Dropdowns & popovers pulse ease-out duration (90-120ms).
pub const POPOVER_PULSE_DURATION: Duration = Duration::from_millis(105);
/// `V4-13`: Composer top-edge 1px turn-start sweep duration (exact 180ms).
pub const TURN_START_SWEEP_DURATION: Duration = Duration::from_millis(180);
/// `V4-13`: Settings Peers host/relay lock confirmation feedback duration (exact 200ms).
pub const PEER_LOCK_FEEDBACK_DURATION: Duration = Duration::from_millis(200);

/// Fixed width (DIP) shared by inline Approval primary confirm buttons (`V4-11`).
pub const APPROVAL_PRIMARY_BTN_WIDTH: f32 = 82.0;

static COLD_START_IGNITION_CLAIMED: AtomicBool = AtomicBool::new(false);

/// Process-lifetime guard ensuring cold-start precision ignition (`V4-10`) runs at most once per
/// process launch and never replays when reopening the main window from the system tray.
#[derive(Debug, Clone, Copy, Default)]
pub struct ColdStartIgnitionClaimed;

impl ColdStartIgnitionClaimed {
    /// Atomically claims the one-shot cold-start ignition slot, returning `true` only on the first call.
    pub fn claim_once() -> bool {
        !COLD_START_IGNITION_CLAIMED.swap(true, Ordering::AcqRel)
    }

    pub fn is_claimed() -> bool {
        COLD_START_IGNITION_CLAIMED.load(Ordering::Acquire)
    }
}

/// Standard cubic ease-out (`1 - (1 - t)^3`) matching `gpui_base::animation::ease_out_cubic`.
#[inline]
pub fn ease_out_cubic(t: f32) -> f32 {
    let t = t.clamp(0.0, 1.0);
    let inv = 1.0 - t;
    1.0 - inv * inv * inv
}

/// Returns NSH's critically-damped [`Spring`] (`response = 200ms`, `damping_ratio = 1.0`)
/// guaranteeing zero overshoot and velocity-preserving mid-flight retargeting (`V4-12`).
pub fn critically_damped_spring() -> Spring {
    Spring::new(CRITICALLY_DAMPED_SPRING_RESPONSE.as_secs_f32() * 1000.0).damping_ratio(1.0)
}

/// Returns `Easing::Bezier(0.05, 0.95, 0.15, 1.00)` for 90-120ms popover pulse ease-out (`V4-12`).
pub const fn popover_pulse_easing() -> Easing {
    Easing::Bezier(0.05, 0.95, 0.15, 1.00)
}

/// Returns NSH [`Timing`] configured for the 105ms popover pulse ease-out (`V4-12`).
pub const fn popover_pulse_timing() -> Timing {
    Timing::new(
        POPOVER_PULSE_DURATION.as_millis() as f32,
        popover_pulse_easing(),
    )
}

/// Evaluates a CSS cubic-bezier `(x1, y1, x2, y2)` at normalized time `x` in `[0, 1]`.
pub fn sample_cubic_bezier(x1: f32, y1: f32, x2: f32, y2: f32, x: f32) -> f32 {
    let x = x.clamp(0.0, 1.0);
    if x <= 0.0 {
        return 0.0;
    }
    if x >= 1.0 {
        return 1.0;
    }
    let bez = |t: f32, p1: f32, p2: f32| -> f32 {
        let u = 1.0 - t;
        3.0 * u * u * t * p1 + 3.0 * u * t * t * p2 + t * t * t
    };
    let mut lo = 0.0_f32;
    let mut hi = 1.0_f32;
    let mut t = x;
    for _ in 0..16 {
        t = 0.5 * (lo + hi);
        let cx = bez(t, x1, x2);
        if (cx - x).abs() < 1e-6 {
            break;
        }
        if cx < x {
            lo = t;
        } else {
            hi = t;
        }
    }
    bez(t, y1, y2).clamp(0.0, 1.0)
}

/// Evaluates the 105ms popover pulse curve at elapsed duration `elapsed` (`0.0..=1.0`).
/// Immediately returns `1.0` when `reduce_motion` is `true`.
pub fn sample_popover_pulse_at(elapsed: Duration, reduce_motion: bool) -> f32 {
    if reduce_motion {
        return 1.0;
    }
    let t = (elapsed.as_secs_f32() / POPOVER_PULSE_DURATION.as_secs_f32()).clamp(0.0, 1.0);
    sample_cubic_bezier(0.05, 0.95, 0.15, 1.00, t)
}

fn sub_progress(elapsed: Duration, start_ms: u64, end_ms: u64) -> f32 {
    let e_ms = elapsed.as_secs_f32() * 1000.0;
    let s = start_ms as f32;
    let e = end_ms as f32;
    if e <= s {
        return if e_ms >= s { 1.0 } else { 0.0 };
    }
    let raw = ((e_ms - s) / (e - s)).clamp(0.0, 1.0);
    ease_out_cubic(raw)
}

/// Sampled 3-beat channels for the cold-start empty-state precision ignition (`V4-10`).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct IgnitionSample {
    pub active: bool,
    /// `0..=1`: `✧` brand emblem hairline bracket expansion (0..130ms).
    pub emblem_expand: f32,
    /// `0..=1`: 「薛定谔的魔盒」 title horizontal Block Wipe reveal (80..230ms).
    pub title_wipe: f32,
    /// `0..=1`: empty-state composer top-edge 1px Trim Path sweep (170..350ms).
    pub dock_trim: f32,
}

impl IgnitionSample {
    pub const SETTLED: Self = Self {
        active: false,
        emblem_expand: 1.0,
        title_wipe: 1.0,
        dock_trim: 1.0,
    };
}

/// One-shot finite state machine for cold-start empty-state precision ignition (`V4-10`, <= 360ms).
///
/// Consumed permanently once completed, interrupted (typing, clicking, switching thread, opening
/// overlays), or skipped (`reduce_motion == true`, tray reopen, or non-empty initial thread).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ColdStartIgnitionState {
    Active { started_at: Instant },
    Consumed,
}

impl ColdStartIgnitionState {
    pub fn new(should_ignite: bool, reduce_motion: bool, now: Instant) -> Self {
        if should_ignite && !reduce_motion {
            Self::Active { started_at: now }
        } else {
            Self::Consumed
        }
    }

    pub const fn is_active(&self) -> bool {
        matches!(self, Self::Active { .. })
    }

    /// Immediately settles and consumes ignition (called on typing, clicks, thread switch, etc.).
    /// Returns `true` if ignition was actively playing and just got interrupted.
    pub fn interrupt(&mut self) -> bool {
        if matches!(self, Self::Active { .. }) {
            *self = Self::Consumed;
            true
        } else {
            false
        }
    }

    pub fn sample(&mut self, now: Instant, reduce_motion: bool) -> IgnitionSample {
        let Self::Active { started_at } = *self else {
            return IgnitionSample::SETTLED;
        };
        if reduce_motion {
            *self = Self::Consumed;
            return IgnitionSample::SETTLED;
        }
        let elapsed = now.saturating_duration_since(started_at);
        if elapsed >= COLD_START_IGNITION_DURATION {
            *self = Self::Consumed;
            return IgnitionSample::SETTLED;
        }
        IgnitionSample {
            active: true,
            emblem_expand: sub_progress(elapsed, 0, 130),
            title_wipe: sub_progress(elapsed, 80, 230),
            dock_trim: sub_progress(elapsed, 170, 350),
        }
    }
}

/// Finite 140ms one-shot bottom-edge sweep state for Send & Approve buttons (`V4-11`).
///
/// Releases its active slot immediately after 140ms so idle frames stay at 0.
#[derive(Debug, Clone, Default)]
pub struct BottomEdgeSweepState {
    active: Option<(String, Instant)>,
}

impl BottomEdgeSweepState {
    pub const COMPOSER_SEND_KEY: &'static str = "composer-send";

    pub fn approve_key(card_id: &str) -> String {
        format!("approve::{card_id}")
    }

    pub fn trigger(&mut self, key: impl Into<String>, now: Instant, reduce_motion: bool) -> bool {
        if reduce_motion {
            self.active = None;
            return false;
        }
        self.active = Some((key.into(), now));
        true
    }

    pub fn sample(&mut self, key: &str, now: Instant, reduce_motion: bool) -> Option<f32> {
        if reduce_motion {
            self.active = None;
            return None;
        }
        let (active_key, started_at) = self.active.as_ref()?;
        let elapsed = now.saturating_duration_since(*started_at);
        if elapsed >= CORE_BUTTON_SWEEP_DURATION {
            self.active = None;
            return None;
        }
        if active_key != key {
            return None;
        }
        let t = (elapsed.as_secs_f32() / CORE_BUTTON_SWEEP_DURATION.as_secs_f32()).clamp(0.0, 1.0);
        Some(ease_out_cubic(t))
    }

    /// Returns the active `(card_id, eased_progress)` if an approval sweep is currently running.
    pub fn sample_active_approval(
        &mut self,
        now: Instant,
        reduce_motion: bool,
    ) -> Option<(String, f32)> {
        if reduce_motion {
            self.active = None;
            return None;
        }
        let (active_key, started_at) = self.active.as_ref()?;
        let elapsed = now.saturating_duration_since(*started_at);
        if elapsed >= CORE_BUTTON_SWEEP_DURATION {
            self.active = None;
            return None;
        }
        let card_id = active_key.strip_prefix("approve::")?;
        let t = (elapsed.as_secs_f32() / CORE_BUTTON_SWEEP_DURATION.as_secs_f32()).clamp(0.0, 1.0);
        Some((card_id.to_string(), ease_out_cubic(t)))
    }

    pub fn is_active_at(&mut self, now: Instant, reduce_motion: bool) -> bool {
        if reduce_motion {
            self.active = None;
            return false;
        }
        if let Some((_, started_at)) = self.active
            && now.saturating_duration_since(started_at) >= CORE_BUTTON_SWEEP_DURATION
        {
            self.active = None;
        }
        self.active.is_some()
    }
}

/// Truthful foreground execution signal priority for the composer status strip (`V4-13`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ForegroundSignalState {
    #[default]
    Idle,
    Running,
    PendingAttention,
    Error,
}

/// One-shot 180ms top-edge sweep when a foreground turn genuinely starts (`V4-13`).
///
/// Immediately cancels if `reduce_motion` is enabled or the thread leaves `ForegroundSignalState::Running`.
#[derive(Debug, Clone, Default)]
pub struct TurnStartSweepState {
    active: Option<(String, Instant)>,
}

impl TurnStartSweepState {
    pub fn trigger(
        &mut self,
        thread_id: impl Into<String>,
        now: Instant,
        reduce_motion: bool,
    ) -> bool {
        if reduce_motion {
            self.active = None;
            return false;
        }
        self.active = Some((thread_id.into(), now));
        true
    }

    /// Transfers an active sweep from an optimistic placeholder thread ID to its committed ID.
    pub fn rekey(&mut self, old_thread_id: &str, new_thread_id: impl Into<String>) {
        if let Some((ref mut tid, _)) = self.active
            && tid == old_thread_id
        {
            *tid = new_thread_id.into();
        }
    }

    pub fn sample(
        &mut self,
        thread_id: &str,
        signal: ForegroundSignalState,
        now: Instant,
        reduce_motion: bool,
    ) -> Option<f32> {
        if reduce_motion {
            self.active = None;
            return None;
        }
        let (active_tid, started_at) = self.active.as_ref()?;
        if active_tid != thread_id {
            return None;
        }
        if signal != ForegroundSignalState::Running {
            self.active = None;
            return None;
        }
        let elapsed = now.saturating_duration_since(*started_at);
        if elapsed >= TURN_START_SWEEP_DURATION {
            self.active = None;
            return None;
        }
        let t = (elapsed.as_secs_f32() / TURN_START_SWEEP_DURATION.as_secs_f32()).clamp(0.0, 1.0);
        Some(ease_out_cubic(t))
    }

    pub fn is_active_at(&mut self, now: Instant, reduce_motion: bool) -> bool {
        if reduce_motion {
            self.active = None;
            return false;
        }
        if let Some((_, started_at)) = self.active
            && now.saturating_duration_since(started_at) >= TURN_START_SWEEP_DURATION
        {
            self.active = None;
        }
        self.active.is_some()
    }
}

/// One-shot 200ms lock confirmation state for Settings `Peers` host & relay badges (`V4-13`).
#[derive(Debug, Clone, Default)]
pub struct PeerLockFeedbackState {
    active: BTreeMap<String, Instant>,
}

impl PeerLockFeedbackState {
    pub const RELAY_KEY: &'static str = "__relay__";

    pub fn trigger(&mut self, key: impl Into<String>, now: Instant, reduce_motion: bool) -> bool {
        if reduce_motion {
            self.active.clear();
            return false;
        }
        self.active.insert(key.into(), now);
        true
    }

    pub fn sample(&mut self, key: &str, now: Instant, reduce_motion: bool) -> Option<f32> {
        if reduce_motion {
            self.active.clear();
            return None;
        }
        let started_at = self.active.get(key).copied()?;
        let elapsed = now.saturating_duration_since(started_at);
        if elapsed >= PEER_LOCK_FEEDBACK_DURATION {
            self.active.remove(key);
            return None;
        }
        let t =
            (elapsed.as_secs_f32() / PEER_LOCK_FEEDBACK_DURATION.as_secs_f32()).clamp(0.0, 1.0);
        Some(ease_out_cubic(t))
    }

    pub fn prune_and_is_active(&mut self, now: Instant, reduce_motion: bool) -> bool {
        if reduce_motion {
            self.active.clear();
            return false;
        }
        self.active.retain(|_, started_at| {
            now.saturating_duration_since(*started_at) < PEER_LOCK_FEEDBACK_DURATION
        });
        !self.active.is_empty()
    }
}

/// Per-render snapshot synced by the shell root for `composer/`, `cards/`, and `thread/`
/// so child renderers stay stateless and zero-allocation (`V4-10`, `V4-11`, `V4-12`, `V4-13`).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ShellMotionSnapshot {
    pub ignition_active: bool,
    pub ignition_emblem_expand: f32,
    pub ignition_title_wipe: f32,
    pub ignition_dock_trim: f32,
    pub send_button_sweep: Option<f32>,
    pub approve_card_sweep: Option<(String, f32)>,
    pub turn_start_sweep: Option<f32>,
    pub foreground_signal: ForegroundSignalState,
    pub composer_menu_gen: u64,
    pub slash_menu_gen: u64,
    pub mention_menu_gen: u64,
    pub workspace_quick_menu_gen: u64,
    pub header_more_menu_gen: u64,
    pub palette_open_gen: u64,
}

// ============================================================================
// Scheme B4 · 阶梯推进（Directional Scan）running indicator (`WO-061` / `WO-062`)
// ============================================================================

/// Rounded 2×10 bar sprite SVG used by the B4 Directional Scan running indicator.
pub const RUNNING_BAR_2X10_SVG: &[u8] = br#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 2 10"><rect width="2" height="10" rx="1" fill="currentColor"/></svg>"#;

/// Single pose for one bar in [`RunningBars`] (`sy <= 1.0` keeps rasterization sharp).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct RunningBarPose {
    pub sy: f32,
    pub tx: f32,
    pub alpha: f32,
}

impl RunningBarPose {
    pub const fn new(sy: f32, tx: f32, alpha: f32) -> Self {
        Self { sy, tx, alpha }
    }
}

/// Data-driven specification for one bar of a multi-bar running indicator (`WO-061`).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct RunningBarSpec {
    pub x: f32,
    pub w: f32,
    pub h: f32,
    pub tint: f32,
    pub period_ms: u64,
    pub alternate: bool,
    pub phase: f32,
    pub from: RunningBarPose,
    pub to: RunningBarPose,
}

/// Full variant definition for the sidebar running indicator (`WO-061` / `WO-062`).
#[derive(Debug, Clone, Copy)]
pub struct RunningBars {
    pub max_fps: f32,
    pub bars: &'static [RunningBarSpec],
    pub reduce_motion: &'static [RunningBarPose],
}

/// Scheme B4 · 阶梯推进（Directional Scan）：
/// 3×2px bars at x = 1.0 / 5.0 / 9.0 (gap 2.0px, 1px left/right margin in 12×12),
/// height 6.6→8.0px (sy 0.66→0.80), alpha 0.30→1.0, 1500ms alternating cycle,
/// left→right phase [0.24, 0.12, 0.0], 24 fps cap.
pub const RUNNING_B4: RunningBars = RunningBars {
    max_fps: 24.0,
    bars: &[
        RunningBarSpec {
            x: 1.0,
            w: 2.0,
            h: 10.0,
            tint: 1.0,
            period_ms: 1500,
            alternate: true,
            phase: 0.24,
            from: RunningBarPose::new(0.66, 0.0, 0.3),
            to: RunningBarPose::new(0.8, 0.0, 1.0),
        },
        RunningBarSpec {
            x: 5.0,
            w: 2.0,
            h: 10.0,
            tint: 1.0,
            period_ms: 1500,
            alternate: true,
            phase: 0.12,
            from: RunningBarPose::new(0.66, 0.0, 0.3),
            to: RunningBarPose::new(0.8, 0.0, 1.0),
        },
        RunningBarSpec {
            x: 9.0,
            w: 2.0,
            h: 10.0,
            tint: 1.0,
            period_ms: 1500,
            alternate: true,
            phase: 0.0,
            from: RunningBarPose::new(0.66, 0.0, 0.3),
            to: RunningBarPose::new(0.8, 0.0, 1.0),
        },
    ],
    reduce_motion: &[
        RunningBarPose::new(0.66, 0.0, 0.45),
        RunningBarPose::new(0.73, 0.0, 0.72),
        RunningBarPose::new(0.8, 0.0, 1.0),
    ],
};

/// Quadratic ease-in-out used by Scheme B4 alternating directional scan bars.
#[inline]
fn ease_in_out_quad(t: f32) -> f32 {
    let t = t.clamp(0.0, 1.0);
    if t < 0.5 {
        2.0 * t * t
    } else {
        1.0 - (-2.0 * t + 2.0).powi(2) / 2.0
    }
}

/// Samples the 3 bar poses of [`RunningBars`] at `elapsed` (quantized to `max_fps`),
/// returning the exact static stepped pose immediately when `reduce_motion` is `true`.
pub fn sample_running_bars(
    spec: &RunningBars,
    elapsed: Duration,
    reduce_motion: bool,
) -> Vec<RunningBarPose> {
    if reduce_motion {
        return spec.reduce_motion.to_vec();
    }
    let elapsed_secs = if spec.max_fps > 0.0 {
        (elapsed.as_secs_f32() * spec.max_fps).floor() / spec.max_fps
    } else {
        elapsed.as_secs_f32()
    };
    spec.bars
        .iter()
        .map(|bar| {
            let period_secs = (bar.period_ms as f32 / 1000.0).max(0.001);
            let cycle = (elapsed_secs / period_secs + bar.phase).rem_euclid(1.0);
            let tri = if bar.alternate {
                if cycle < 0.5 {
                    cycle * 2.0
                } else {
                    (1.0 - cycle) * 2.0
                }
            } else {
                cycle
            };
            let k = ease_in_out_quad(tri);
            RunningBarPose::new(
                bar.from.sy + (bar.to.sy - bar.from.sy) * k,
                bar.from.tx + (bar.to.tx - bar.from.tx) * k,
                bar.from.alpha + (bar.to.alpha - bar.from.alpha) * k,
            )
        })
        .collect()
}

/// Renders a 12×12 Scheme B4 multi-bar indicator using sampled poses in NSH `view()` primitives.
pub fn render_running_bars(
    spec: &RunningBars,
    color: Hsla,
    elapsed: Duration,
    reduce_motion: bool,
) -> AnyElement {
    let poses = sample_running_bars(spec, elapsed, reduce_motion);
    let children: Vec<AnyElement> = spec
        .bars
        .iter()
        .zip(poses)
        .map(|(bar, pose)| {
            let bar_h = bar.h * pose.sy;
            let top_y = (12.0 - bar_h) / 2.0;
            view()
                .absolute()
                .left(px(bar.x + pose.tx))
                .top(px(top_y))
                .w(px(bar.w))
                .h(px(bar_h))
                .rounded_full()
                .bg(color.opacity(bar.tint * pose.alpha))
                .into_element()
        })
        .collect();

    view()
        .size(px(12.))
        .flex_shrink_0()
        .relative()
        .children(children)
        .into_element()
}

/// Renders the Scheme B4 stepped-progress running indicator in emerald green (`theme.good`),
/// falling back to the static stepped pose when `offline` or `theme.reduce_motion` is active.
pub fn render_doing_glint(theme: &NshTheme, elapsed: Duration, offline: bool) -> AnyElement {
    let color = if offline {
        theme.text_ghost
    } else {
        theme.good
    };
    render_running_bars(&RUNNING_B4, color, elapsed, offline || theme.reduce_motion)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn v4_10_cold_start_ignition_plays_once_and_skips_on_interrupt_or_reduce_motion() {
        let t0 = Instant::now();
        let mut ig = ColdStartIgnitionState::new(true, false, t0);
        assert!(ig.is_active());

        let s0 = ig.sample(t0, false);
        assert!(s0.active);
        assert_eq!(s0.emblem_expand, 0.0);
        assert_eq!(s0.title_wipe, 0.0);
        assert_eq!(s0.dock_trim, 0.0);

        let s_mid = ig.sample(t0 + Duration::from_millis(180), false);
        assert!(s_mid.active);
        assert_eq!(s_mid.emblem_expand, 1.0);
        assert!(s_mid.title_wipe > 0.0 && s_mid.title_wipe < 1.0);
        assert!(s_mid.dock_trim > 0.0 && s_mid.dock_trim < 1.0);

        let s_end = ig.sample(t0 + COLD_START_IGNITION_DURATION, false);
        assert_eq!(s_end, IgnitionSample::SETTLED);
        assert!(!ig.is_active());

        let mut ig_int = ColdStartIgnitionState::new(true, false, t0);
        assert!(ig_int.interrupt());
        assert!(!ig_int.interrupt());
        assert_eq!(
            ig_int.sample(t0 + Duration::from_millis(50), false),
            IgnitionSample::SETTLED
        );

        let mut ig_red = ColdStartIgnitionState::new(true, true, t0);
        assert!(!ig_red.is_active());
        assert_eq!(ig_red.sample(t0, true), IgnitionSample::SETTLED);
    }

    #[test]
    fn v4_12_critically_damped_spring_zero_overshoot_and_popover_pulse_monotonic() {
        let spring = critically_damped_spring();
        assert!(spring.settle_ms() > 0.0 && spring.settle_ms() < 400.0);
        let mut prev = 0.0_f32;
        for step in 0..=60 {
            let ms = step as f32 * 8.0;
            let p = spring.progress(ms);
            assert!(p >= prev - 1e-4, "monotonic at {ms}ms: {p} < {prev}");
            assert!(p <= 1.0 + 1e-4, "zero overshoot at {ms}ms: {p}");
            prev = p;
        }
        assert!((spring.progress(400.0) - 1.0).abs() < 1e-3);

        // Popover pulse ease-out is monotonic without overshoot and settles at 0ms under reduce_motion.
        assert_eq!(sample_popover_pulse_at(Duration::ZERO, true), 1.0);
        assert_eq!(sample_popover_pulse_at(Duration::ZERO, false), 0.0);
        assert!(sample_popover_pulse_at(Duration::from_millis(26), false) > 0.6);
        assert_eq!(sample_popover_pulse_at(POPOVER_PULSE_DURATION, false), 1.0);
    }

    #[test]
    fn v4_11_and_v4_13_sweeps_and_b4_running_bars_settle_on_reduce_motion() {
        let t0 = Instant::now();
        let mut btn = BottomEdgeSweepState::default();
        assert!(!btn.trigger(BottomEdgeSweepState::COMPOSER_SEND_KEY, t0, true));
        assert!(btn.trigger(BottomEdgeSweepState::COMPOSER_SEND_KEY, t0, false));
        assert!(
            btn.sample(
                BottomEdgeSweepState::COMPOSER_SEND_KEY,
                t0 + Duration::from_millis(70),
                false
            )
            .is_some()
        );
        assert_eq!(
            btn.sample(
                BottomEdgeSweepState::COMPOSER_SEND_KEY,
                t0 + Duration::from_millis(70),
                true
            ),
            None
        );

        let mut turn = TurnStartSweepState::default();
        assert!(turn.trigger("tmp-1", t0, false));
        turn.rekey("tmp-1", "thr-1");
        assert!(
            turn.sample(
                "thr-1",
                ForegroundSignalState::Running,
                t0 + Duration::from_millis(60),
                false
            )
            .is_some()
        );
        assert_eq!(
            turn.sample(
                "thr-1",
                ForegroundSignalState::PendingAttention,
                t0 + Duration::from_millis(70),
                false
            ),
            None
        );

        let mut peer = PeerLockFeedbackState::default();
        assert!(peer.trigger("host-a", t0, false));
        assert!(peer.prune_and_is_active(t0 + Duration::from_millis(50), false));
        assert!(!peer.prune_and_is_active(t0 + PEER_LOCK_FEEDBACK_DURATION, false));

        // B4 directional scan geometry + reduce_motion stepped pose.
        assert_eq!(RUNNING_B4.max_fps, 24.0);
        assert_eq!(RUNNING_B4.bars.len(), 3);
        let static_poses = sample_running_bars(&RUNNING_B4, Duration::from_millis(300), true);
        assert_eq!(static_poses, RUNNING_B4.reduce_motion);
        assert!(static_poses[0].sy < static_poses[1].sy && static_poses[1].sy < static_poses[2].sy);
        assert!(
            static_poses[0].alpha < static_poses[1].alpha
                && static_poses[1].alpha < static_poses[2].alpha
        );

        let live_poses = sample_running_bars(&RUNNING_B4, Duration::from_millis(300), false);
        assert_eq!(live_poses.len(), 3);
        for pose in live_poses {
            assert!((0.65..=0.81).contains(&pose.sy));
            assert!((0.29..=1.01).contains(&pose.alpha));
        }
    }
}
