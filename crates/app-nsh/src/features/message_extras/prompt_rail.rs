//! Right-edge compact clustered Prompt Anchor Rail with Dock-style fisheye wave hover,
//! remote target fidelity (`host_id` + `shared_workspace_id`), `reduce_motion`-aware native
//! spring animation, and zero idle repaints (`WO-210`, `WO-200 §5.4`, GPUI `prompt_rail.rs` 1:1).

use std::ops::Range;
use std::rc::Rc;

use nsh_core::TransformKind;
use nsh_core::element::try_os;
use nsh_core::prelude::*;
use workbench_core::model::{ThreadPromptAnchor, ThreadSummary, TranscriptItem, WorkbenchStore};

use crate::contracts::{CardTargetContext, FeatureCtx, PromptRailHostContext, UiIntent};
use crate::features::transcript::stream::{
    LiveTranscriptViewportPosition, read_live_transcript_viewport,
};
use crate::store::{Origin, UiStore};
use crate::theme::{NshTheme, current_theme};

use super::{MessageExtrasController, extras_ui_font_px};

pub const PROMPT_RAIL_MIN_VIEWPORT_WIDTH: f32 = 820.0;
pub const PROMPT_RAIL_MIN_MAIN_WIDTH: f32 = 480.0;
/// Resting interactive lane width (DIP), kept clear of the right content resizer.
pub const HIT: f32 = 24.0;
/// Right-edge inset bounds (DIP).
pub const RAIL_RIGHT_MIN: f32 = 4.0;
pub const RAIL_RIGHT_EDGE: f32 = 10.0;
/// Expanded hit lane width (DIP) while hovered so the full stretched wave bar remains clickable.
pub const WAVE_HIT_WIDTH: f32 = 34.0;
/// Transparent right padding (DIP) on the preview card wrapper bridging the gap with zero dead zone.
pub const PREVIEW_BRIDGE_GAP: f32 = 8.0;
pub const PROMPT_RAIL_PREVIEW_MARGIN: f32 = 12.0;
pub const PROMPT_RAIL_PREVIEW_WIDTH: f32 = 288.0;
pub const PROMPT_RAIL_PREVIEW_ESTIMATED_HEIGHT: f32 = 88.0;

/// Fixed center-to-center vertical pitch (DIP) between adjacent ticks in the compact cluster.
pub const TICK_PITCH_DEFAULT: f32 = 11.0;
/// Maximum visible ticks in one compact cluster before centered window slicing activates.
pub const MAX_VISIBLE_TICKS: usize = 36;
/// Vertical safety margin (DIP) reserved above and below the cluster for overflow cues.
pub const CLUSTER_VERTICAL_MARGIN: f32 = 24.0;
/// Window shift step when scrolling the wheel or clicking overflow cues on >36-turn threads.
pub const OVERFLOW_WHEEL_STEP: isize = 6;
pub const OVERFLOW_CLICK_STEP: isize = 12;

/// Compact bar geometry constants (DIP) for resting & Dock-style fisheye wave states.
pub const TICK_WIDTH_REST: f32 = 10.0;
pub const TICK_WIDTH_ACTIVE_REST: f32 = 14.0;
pub const TICK_WIDTH_WAVE_0: f32 = 29.0;
pub const TICK_WIDTH_WAVE_1: f32 = 21.0;
pub const TICK_WIDTH_WAVE_2: f32 = 15.0;
pub const TICK_THICKNESS_REST: f32 = 2.0;
pub const TICK_THICKNESS_EMPHASIS: f32 = 2.5;

/// Critically-damped spring parameters (`WO-200 §5.4`: `Spring::new(140.).damping_ratio(1.)`).
pub const WAVE_SPRING_RESPONSE_MS: f32 = 140.0;
pub const WAVE_SPRING_DAMPING_RATIO: f32 = 1.0;
pub const WAVE_WIDTH_EPSILON_DIP: f32 = 0.15;

/// Returns the critically-damped NSH [`Spring`] for Prompt Anchor Rail wave transitions.
pub fn wave_spring() -> Spring {
    Spring::new(WAVE_SPRING_RESPONSE_MS).damping_ratio(WAVE_SPRING_DAMPING_RATIO)
}

/// Visual & behavioral state of one tick on the Prompt Anchor Rail (`WO-028`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PromptAnchorTickState {
    LoadingTarget,
    Active,
    Loaded,
    Unloaded,
}

impl PromptAnchorTickState {
    pub const fn badge_label(self) -> &'static str {
        match self {
            Self::LoadingTarget => "正在加载…",
            Self::Active => "当前位置",
            Self::Loaded => "已加载",
            Self::Unloaded => "未加载 · 点击加载",
        }
    }
}

/// Returns `true` when the Prompt Anchor Rail has at least one anchor and enough horizontal space.
pub fn should_show_prompt_anchor_rail(
    anchor_count: usize,
    viewport_width: f32,
    main_width: f32,
) -> bool {
    anchor_count > 0
        && viewport_width.is_finite()
        && main_width.is_finite()
        && viewport_width >= PROMPT_RAIL_MIN_VIEWPORT_WIDTH
        && main_width >= PROMPT_RAIL_MIN_MAIN_WIDTH
}

/// Computes the rail's right inset (DIP) along the main conversation pane's right edge.
pub fn rail_right(main_width: f32, content_width: f32) -> f32 {
    let gutter = ((main_width - content_width) / 2.0).max(32.0);
    (gutter - (HIT + 4.0)).clamp(RAIL_RIGHT_MIN, RAIL_RIGHT_EDGE)
}

/// Returns `true` if `anchor` is currently loaded in `thread`'s resident transcript window.
pub fn is_prompt_anchor_loaded(anchor: &ThreadPromptAnchor, thread: &ThreadSummary) -> bool {
    if thread
        .transcript
        .iter()
        .any(|item| item.id() == anchor.item_id)
    {
        return true;
    }
    if let Some(earliest) = thread.earliest_loaded_seq {
        return anchor.item_seq >= earliest;
    }
    thread.archived_history_pages.is_empty() && !thread.has_older_history
}

/// Returns the index of the first loaded anchor strictly when at least one unloaded anchor precedes
/// it (`idx > 0`).
pub fn first_loaded_anchor_index(
    anchors: &[ThreadPromptAnchor],
    thread: &ThreadSummary,
) -> Option<usize> {
    let first_loaded = if let Some(seq) = thread.earliest_loaded_seq {
        let pos = anchors.partition_point(|anchor| anchor.item_seq < seq);
        (pos < anchors.len()).then_some(pos)?
    } else {
        anchors
            .iter()
            .position(|anchor| is_prompt_anchor_loaded(anchor, thread))?
    };
    (first_loaded > 0).then_some(first_loaded)
}

/// Resolves the single authoritative [`PromptAnchorTickState`] for one anchor tick.
pub fn resolve_prompt_anchor_tick_state(
    anchor: &ThreadPromptAnchor,
    is_loaded: bool,
    active_anchor_id: Option<&str>,
    pending_jump_item_id: Option<&str>,
) -> PromptAnchorTickState {
    if pending_jump_item_id == Some(anchor.item_id.as_str()) {
        PromptAnchorTickState::LoadingTarget
    } else if active_anchor_id == Some(anchor.item_id.as_str()) && is_loaded {
        PromptAnchorTickState::Active
    } else if is_loaded {
        PromptAnchorTickState::Loaded
    } else {
        PromptAnchorTickState::Unloaded
    }
}

/// Computes which prompt anchor corresponds to the current virtual-list scroll position (`WO-028`).
pub fn compute_active_prompt_anchor_id(
    anchors: &[ThreadPromptAnchor],
    transcript: &[TranscriptItem],
    top_transcript_index: Option<usize>,
    is_at_bottom: bool,
) -> Option<String> {
    if anchors.is_empty() || transcript.is_empty() {
        return None;
    }

    let mut first_loaded_id: Option<&str> = None;
    let mut last_loaded_id: Option<&str> = None;
    let mut latest_at_or_before_top: Option<&str> = None;
    let top_ix = top_transcript_index.unwrap_or(0);

    for anchor in anchors {
        if let Some(raw_ix) = transcript
            .iter()
            .position(|item| item.id() == anchor.item_id)
        {
            if first_loaded_id.is_none() {
                first_loaded_id = Some(anchor.item_id.as_str());
            }
            last_loaded_id = Some(anchor.item_id.as_str());
            if raw_ix <= top_ix {
                latest_at_or_before_top = Some(anchor.item_id.as_str());
            }
        }
    }

    if is_at_bottom {
        return last_loaded_id.map(str::to_string);
    }

    latest_at_or_before_top
        .or(first_loaded_id)
        .map(str::to_string)
}

/// Geometry of a single tick row inside the vertically centered compact cluster (`WO-060`).
#[derive(Debug, Clone, PartialEq)]
pub struct CompactTickSlot {
    pub anchor_index: usize,
    pub row_top: f32,
    pub row_height: f32,
    pub center_y: f32,
}

/// Complete compact cluster layout plan for one render pass (`WO-060`).
#[derive(Debug, Clone, PartialEq)]
pub struct CompactRailLayout {
    pub visible_range: Range<usize>,
    pub cluster_top: f32,
    pub cluster_height: f32,
    pub has_more_above: bool,
    pub has_more_below: bool,
    pub slots: Vec<CompactTickSlot>,
}

/// Clusters prompt ticks tightly around the vertical center of `available_height` with a fixed
/// `11 DIP` center-to-center pitch (1:1 GPUI `prompt_rail.rs`).
pub fn compute_compact_rail_layout(
    total_anchors: usize,
    available_height: f32,
    focus_index: Option<usize>,
) -> CompactRailLayout {
    let avail = if available_height.is_finite() {
        available_height.max(0.0)
    } else {
        0.0
    };
    if total_anchors == 0 || avail <= 0.0 {
        return CompactRailLayout {
            visible_range: 0..0,
            cluster_top: 0.0,
            cluster_height: 0.0,
            has_more_above: false,
            has_more_below: false,
            slots: Vec::new(),
        };
    }

    let (pitch, max_by_height) = if avail < TICK_PITCH_DEFAULT {
        (avail.max(1.0), 1usize)
    } else {
        let safe_h = (avail - CLUSTER_VERTICAL_MARGIN)
            .max(TICK_PITCH_DEFAULT)
            .min(avail);
        (
            TICK_PITCH_DEFAULT,
            ((safe_h / TICK_PITCH_DEFAULT).floor() as usize).max(1),
        )
    };
    let max_visible = max_by_height.min(MAX_VISIBLE_TICKS).max(1);
    let visible_count = total_anchors.min(max_visible);

    let start = if total_anchors <= visible_count {
        0
    } else {
        let center = focus_index
            .unwrap_or_else(|| total_anchors.saturating_sub(1))
            .min(total_anchors - 1);
        let half = visible_count / 2;
        center
            .saturating_sub(half)
            .min(total_anchors - visible_count)
    };
    let end = start + visible_count;

    let cluster_height = (visible_count as f32 * pitch).min(avail);
    let cluster_top = ((avail - cluster_height) * 0.5).max(0.0);

    let slots = (start..end)
        .enumerate()
        .map(|(slot_ix, anchor_index)| {
            let row_top = cluster_top + slot_ix as f32 * pitch;
            CompactTickSlot {
                anchor_index,
                row_top,
                row_height: pitch,
                center_y: row_top + pitch * 0.5,
            }
        })
        .collect();

    CompactRailLayout {
        visible_range: start..end,
        cluster_top,
        cluster_height,
        has_more_above: start > 0,
        has_more_below: end < total_anchors,
        slots,
    }
}

/// Pure declarative target geometry and color emphasis for one tick under the Dock-style fisheye
/// wave curve (`WO-060`).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct WaveTickMetrics {
    pub width: f32,
    pub thickness: f32,
    /// Accent blend ratio (`0.0` = neutral muted gray, `1.0` = full brand/semantic accent).
    pub accent_mix: f32,
    pub opacity: f32,
}

impl WaveTickMetrics {
    /// Returns the normalized `ScaleX` ratio against the fixed `29 DIP` base bar (`WO-200 §5.4`).
    pub fn scale_x(self) -> f32 {
        (self.width / TICK_WIDTH_WAVE_0).clamp(0.05, 1.0)
    }
}

/// Computes target bar width, thickness, accent blend ratio, and opacity purely from
/// `(index, hovered_index, state)` with zero timers or mutable state (1:1 GPUI `prompt_rail.rs`).
pub fn compute_wave_tick_metrics(
    index: usize,
    hovered_index: Option<usize>,
    state: PromptAnchorTickState,
) -> WaveTickMetrics {
    let is_active = state == PromptAnchorTickState::Active;
    let is_loading = state == PromptAnchorTickState::LoadingTarget;
    let is_unloaded = state == PromptAnchorTickState::Unloaded;

    if let Some(hovered) = hovered_index {
        match index.abs_diff(hovered) {
            0 => WaveTickMetrics {
                width: TICK_WIDTH_WAVE_0,
                thickness: TICK_THICKNESS_EMPHASIS,
                accent_mix: 1.0,
                opacity: 0.98,
            },
            1 => WaveTickMetrics {
                width: TICK_WIDTH_WAVE_1,
                thickness: if is_active || is_loading {
                    TICK_THICKNESS_EMPHASIS
                } else {
                    TICK_THICKNESS_REST
                },
                accent_mix: if is_loading { 0.85 } else { 0.55 },
                opacity: 0.82,
            },
            2 => WaveTickMetrics {
                width: TICK_WIDTH_WAVE_2,
                thickness: if is_active || is_loading {
                    TICK_THICKNESS_EMPHASIS
                } else {
                    TICK_THICKNESS_REST
                },
                accent_mix: if is_loading { 0.85 } else { 0.30 },
                opacity: 0.66,
            },
            _ => {
                if is_loading {
                    WaveTickMetrics {
                        width: TICK_WIDTH_ACTIVE_REST,
                        thickness: TICK_THICKNESS_EMPHASIS,
                        accent_mix: 1.0,
                        opacity: 0.88,
                    }
                } else if is_active {
                    WaveTickMetrics {
                        width: TICK_WIDTH_ACTIVE_REST,
                        thickness: TICK_THICKNESS_EMPHASIS,
                        accent_mix: 1.0,
                        opacity: 0.84,
                    }
                } else {
                    WaveTickMetrics {
                        width: TICK_WIDTH_REST,
                        thickness: TICK_THICKNESS_REST,
                        accent_mix: 0.0,
                        opacity: if is_unloaded { 0.30 } else { 0.44 },
                    }
                }
            }
        }
    } else if is_loading {
        WaveTickMetrics {
            width: TICK_WIDTH_ACTIVE_REST,
            thickness: TICK_THICKNESS_EMPHASIS,
            accent_mix: 1.0,
            opacity: 0.90,
        }
    } else if is_active {
        WaveTickMetrics {
            width: TICK_WIDTH_ACTIVE_REST,
            thickness: TICK_THICKNESS_EMPHASIS,
            accent_mix: 1.0,
            opacity: 0.88,
        }
    } else {
        WaveTickMetrics {
            width: TICK_WIDTH_REST,
            thickness: TICK_THICKNESS_REST,
            accent_mix: 0.0,
            opacity: if is_unloaded { 0.32 } else { 0.48 },
        }
    }
}

/// Linearly interpolates RGB from `base` toward `accent` by `accent_ratio` and applies
/// `target_alpha`, returning the resulting [`Hsla`].
pub fn mix_hsla(base: Hsla, accent: Hsla, accent_ratio: f32, target_alpha: f32) -> Hsla {
    let t = accent_ratio.clamp(0.0, 1.0);
    let b = Rgba::from(base);
    let a = Rgba::from(accent);
    Hsla::from(Rgba {
        r: b.r + (a.r - b.r) * t,
        g: b.g + (a.g - b.g) * t,
        b: b.b + (a.b - b.b) * t,
        a: target_alpha.clamp(0.0, 1.0),
    })
}

fn wave_tick_color(
    metrics: WaveTickMetrics,
    state: PromptAnchorTickState,
    theme: &NshTheme,
) -> Hsla {
    let accent = if state == PromptAnchorTickState::LoadingTarget {
        theme.signal_running
    } else {
        theme.brand
    };
    mix_hsla(
        theme.text_faint,
        accent,
        metrics.accent_mix,
        metrics.opacity,
    )
}

/// Clamps the hover preview card's `top` coordinate (DIP) within `[margin, viewport_height - card_height - margin]`.
pub fn clamp_preview_card_top(
    tick_center_y: f32,
    card_height: f32,
    viewport_height: f32,
    margin: f32,
) -> f32 {
    let safe_margin = margin.max(0.0);
    let min_top = safe_margin;
    let max_top = (viewport_height - card_height - safe_margin).max(min_top);
    let desired = tick_center_y - card_height * 0.5;
    desired.clamp(min_top, max_top)
}

/// Resolved Prompt Anchor Rail target + anchors preserving exact remote `(host_id, shared_workspace_id, thread_id)`.
#[derive(Debug, Clone)]
pub struct ResolvedPromptRailData {
    pub target: CardTargetContext,
    pub anchors: Vec<ThreadPromptAnchor>,
    pub thread: ThreadSummary,
}

/// Authoritatively resolves the active thread target (`Local` or `Remote`) and its prompt anchors.
///
/// Remote threads ALWAYS construct [`CardTargetContext::remote`] with real `host_id` and
/// `shared_workspace_id`, NEVER falling back to local `host_id: None` (`DISPATCH.md §5`, `R2 §四`).
pub fn resolve_prompt_rail_data(model: &WorkbenchStore) -> Option<ResolvedPromptRailData> {
    if let Some(remote) = model.active_remote_thread.as_ref() {
        let anchors = model.prompt_anchors_for_thread(&remote.thread);
        let target = CardTargetContext::remote(
            remote.host_id.clone(),
            Some(remote.shared_workspace_id.clone()),
            remote.summary.thread_id.clone(),
        );
        return Some(ResolvedPromptRailData {
            target,
            anchors,
            thread: remote.thread.clone(),
        });
    }

    let local = model
        .viewing_archived_thread
        .as_ref()
        .or_else(|| model.active_thread())?;
    let anchors = model.prompt_anchors_for_thread(local);
    let target = CardTargetContext::local(local.id.clone());
    Some(ResolvedPromptRailData {
        target,
        anchors,
        thread: local.clone(),
    })
}

/// Cached per-visible-slot wave animation state driving native `TransformKind::ScaleX`
/// without idle repaint loops (`WO-200 §5.4`).
#[derive(Clone)]
pub struct RailSlotAnimation {
    pub animated: Option<AnimatedValue>,
    pub last_target_scale: f32,
}

/// Interactive state for the active Prompt Anchor Rail owned by [`MessageExtrasController`].
#[derive(Default)]
pub struct PromptRailState {
    pub thread_key: String,
    pub hovered: Option<usize>,
    pub hovered_tick: Option<usize>,
    pub hovered_preview: bool,
    pub window_focus: Option<usize>,
    pub active_anchor_id: Option<String>,
    pub pending_jump_item_id: Option<String>,
    pub pending_jump_target: Option<CardTargetContext>,
    pub slot_anims: Vec<RailSlotAnimation>,
}

impl PromptRailState {
    pub fn reset_for_thread(&mut self, next_key: String) {
        if self.thread_key != next_key {
            self.thread_key = next_key;
            self.hovered = None;
            self.hovered_tick = None;
            self.hovered_preview = false;
            self.window_focus = None;
            self.active_anchor_id = None;
            self.pending_jump_item_id = None;
            self.pending_jump_target = None;
            self.stop_all_animations();
            self.slot_anims.clear();
        }
    }

    pub fn clear_hover(&mut self) -> bool {
        let changed = self.hovered.is_some()
            || self.hovered_tick.is_some()
            || self.hovered_preview
            || self.window_focus.is_some();
        self.hovered = None;
        self.hovered_tick = None;
        self.hovered_preview = false;
        self.window_focus = None;
        changed
    }

    pub fn hover_tick(
        &mut self,
        anchor_index: usize,
        over: bool,
        total: usize,
        active: Option<usize>,
    ) -> bool {
        if over {
            if self.hovered.is_none() && self.window_focus.is_none() {
                self.window_focus = active.or_else(|| total.checked_sub(1));
            }
            let changed =
                self.hovered_tick != Some(anchor_index) || self.hovered != Some(anchor_index);
            self.hovered_tick = Some(anchor_index);
            self.hovered = Some(anchor_index);
            changed
        } else if self.hovered_tick == Some(anchor_index) {
            self.hovered_tick = None;
            if !self.hovered_preview {
                self.hovered = None;
                self.window_focus = None;
            }
            true
        } else {
            false
        }
    }

    pub fn hover_preview(&mut self, anchor_index: usize, over: bool) -> bool {
        if over {
            let changed = !self.hovered_preview || self.hovered != Some(anchor_index);
            self.hovered_preview = true;
            self.hovered = Some(anchor_index);
            changed
        } else if self.hovered_preview {
            self.hovered_preview = false;
            if self.hovered_tick.is_none() {
                self.hovered = None;
                self.window_focus = None;
            }
            true
        } else {
            false
        }
    }

    pub fn shift_window(&mut self, delta: isize, total: usize, active: Option<usize>) -> bool {
        if total == 0 {
            return false;
        }
        let current = self
            .window_focus
            .or(active)
            .unwrap_or_else(|| total.saturating_sub(1));
        let next = (current as isize + delta).clamp(0, (total - 1) as isize) as usize;
        if self.window_focus != Some(next) {
            self.window_focus = Some(next);
            true
        } else {
            false
        }
    }

    pub fn stop_all_animations(&mut self) {
        for slot in &self.slot_anims {
            if let Some(anim) = slot.animated {
                anim.stop();
            }
        }
    }

    /// Synchronizes cached per-slot [`AnimatedValue`] handles so only slots whose target scale
    /// actually changed trigger a spring (or immediate `stop() + set()` under `reduce_motion`).
    pub fn sync_slot_scale(
        &mut self,
        slot_ix: usize,
        target_scale: f32,
        reduce_motion: bool,
    ) -> Option<AnimatedValue> {
        if self.slot_anims.len() <= slot_ix {
            let has_os = try_os().is_some();
            self.slot_anims
                .resize_with(slot_ix + 1, || RailSlotAnimation {
                    animated: has_os.then(|| animated_value(target_scale)),
                    last_target_scale: target_scale,
                });
            return self.slot_anims[slot_ix].animated;
        }

        let entry = &mut self.slot_anims[slot_ix];
        let diff_dip = (entry.last_target_scale - target_scale).abs() * TICK_WIDTH_WAVE_0;
        if reduce_motion {
            entry.last_target_scale = target_scale;
            if let Some(anim) = entry.animated {
                anim.stop();
                anim.set(target_scale);
            }
        } else if diff_dip >= WAVE_WIDTH_EPSILON_DIP * 0.25 {
            entry.last_target_scale = target_scale;
            if let Some(anim) = entry.animated {
                let _ = anim.spring(target_scale, wave_spring());
            }
        }
        entry.animated
    }
}

/// Returns `true` strictly when `target` matches the currently active session identity in `model`
/// (`P1-05`: distinguishes local vs remote same-ID threads, distinct remote hosts with same ID,
/// distinct shared workspaces, and closed/empty sessions).
pub fn is_active_prompt_rail_target(model: &WorkbenchStore, target: &CardTargetContext) -> bool {
    let Some(current) = resolve_prompt_rail_data(model) else {
        return false;
    };
    current.target.host_id == target.host_id
        && current.target.thread_id == target.thread_id
        && (target.shared_workspace_id.is_none()
            || current.target.shared_workspace_id == target.shared_workspace_id)
}

/// Resolves the active Prompt Anchor ID for `data` from live transcript viewport telemetry (`P2-02`),
/// falling back cleanly to `manual_active_id` or bottom-anchored state when no live viewport has
/// reported for `data.target` yet.
pub fn resolve_active_prompt_anchor_for_viewport(
    data: &ResolvedPromptRailData,
    live_vp: Option<&LiveTranscriptViewportPosition>,
    manual_active_id: Option<&str>,
) -> Option<String> {
    let matching_vp = live_vp.filter(|vp| {
        let origin_ok = match (&data.target.host_id, &vp.origin) {
            (None, Origin::Local) => true,
            (Some(h), Origin::Remote { host }) => h == host,
            _ => false,
        };
        origin_ok && vp.thread_id == data.target.thread_id
    });
    if let Some(vp) = matching_vp {
        let top_ix = vp
            .top_item_id
            .as_deref()
            .and_then(|id| data.thread.find_transcript_item_index(id))
            .or_else(|| {
                vp.visible_item_ids
                    .iter()
                    .find_map(|id| data.thread.find_transcript_item_index(id))
            });
        let computed = compute_active_prompt_anchor_id(
            &data.anchors,
            &data.thread.transcript,
            top_ix,
            vp.is_at_bottom,
        );
        if top_ix.is_some() || vp.is_at_bottom {
            return computed.or_else(|| manual_active_id.map(str::to_owned));
        }
    }
    manual_active_id.map(str::to_owned).or_else(|| {
        compute_active_prompt_anchor_id(&data.anchors, &data.thread.transcript, None, true)
    })
}

/// Dispatches a target-preserving Prompt Anchor jump:
/// 0. Re-verifies live against `cx.store.model` that `target` STILL matches the active session
///    (`P1-05`); stale clicks from an older session are silently dropped with ZERO intents.
/// 1. Clears hover and records `pending_jump_item_id` when the anchor is not yet resident.
/// 2. Invokes `(host.scroll_to_anchor)(target, Some(anchor.item_seq))` with exact remote
///    `(host_id, shared_workspace_id, thread_id)` or local `CardTargetContext::local(thread_id)`.
/// 3. Dispatches `UiIntent::RevealAnnotation` with exact `(host_id, thread_id, item_id)` so `207`
///    auto-expands folded TurnProcess / ToolGroup containers, mounts the row, and scrolls while
///    strictly respecting `reveal_cancelled`.
pub fn dispatch_prompt_anchor_jump(
    cx: &FeatureCtx,
    ctrl: &MessageExtrasController,
    host: &PromptRailHostContext,
    target: CardTargetContext,
    anchor: &ThreadPromptAnchor,
    is_loaded: bool,
) -> bool {
    let target_still_active = {
        let model = cx.store.model.borrow();
        is_active_prompt_rail_target(&model, &target)
    };
    if !target_still_active {
        return false;
    }

    {
        let mut rail = ctrl.prompt_rail.borrow_mut();
        rail.clear_hover();
        if !is_loaded {
            rail.pending_jump_item_id = Some(anchor.item_id.clone());
            rail.pending_jump_target = Some(target.clone());
        } else {
            rail.pending_jump_item_id = None;
            rail.pending_jump_target = None;
            rail.active_anchor_id = Some(anchor.item_id.clone());
        }
    }
    ctrl.bump_rail();

    // Step 1: Typed target jump (loads missing page on local/remote via SelectThreadAtSeq / OpenRemoteThread).
    (host.scroll_to_anchor)(target.clone(), Some(anchor.item_seq));

    // Step 2: Reveal request so `207` expands folded containers, mounts row, and respects `reveal_cancelled`.
    cx.dispatch(UiIntent::RevealAnnotation {
        host_id: target.host_id.clone(),
        thread_id: target.thread_id.clone(),
        item_id: anchor.item_id.clone(),
        annotation_id: format!("prompt-anchor:{}", anchor.item_id),
    });

    // D13: if synchronous transport disconnect / shutdown rejection occurred and no older-history
    // page request remained active in `PageCoordinatorState`, immediately exit `LoadingTarget`.
    if !is_loaded {
        let sync_unavailable =
            *cx.store.transport_disconnected.borrow() || *cx.store.shutdown_closing.borrow();
        if sync_unavailable
            && !super::coord_has_active_transcript_older(
                &cx.store.page_coordinator.borrow(),
                target.host_id.as_deref(),
                &target.thread_id,
            )
        {
            let _ = clear_pending_rail_jump_for_target(
                ctrl,
                target.host_id.as_deref(),
                &target.thread_id,
            );
        }
    }
    true
}

/// Clears any pending Prompt Rail `LoadingTarget` wait matching `(host_id, thread_id)` when
/// older-history pagination fails synchronously or asynchronously (`D13`).
pub fn clear_pending_rail_jump_for_target(
    ctrl: &MessageExtrasController,
    host_id: Option<&str>,
    thread_id: &str,
) -> bool {
    let cleared = {
        let mut rail = ctrl.prompt_rail.borrow_mut();
        let matches = rail.pending_jump_target.as_ref().is_some_and(|target| {
            target.host_id.as_deref() == host_id && target.thread_id == thread_id
        });
        if matches && rail.pending_jump_item_id.is_some() {
            rail.pending_jump_item_id = None;
            rail.pending_jump_target = None;
            true
        } else {
            false
        }
    };
    if cleared {
        ctrl.bump_rail();
    }
    cleared
}

/// Fallback cleaner for direct `CoreEvent::Error` delivery (outside `PageOutcomeBus`) so failed
/// `LoadOlderTranscriptPage` / `LoadTranscriptUntilSeq` / `LoadRemoteTranscriptPage` /
/// `SelectThreadAtSeq` / `OpenRemoteThread` errors immediately exit Prompt Rail `LoadingTarget`
/// for the matching target (`D13`).
pub fn clear_pending_rail_jump_for_core_error(
    ui: &UiStore,
    ctrl: &MessageExtrasController,
    operation: &str,
) -> bool {
    let trimmed = operation.trim();
    let (base_op, target_arg) = if let Some((prefix, rest)) = trimmed.split_once('(')
        && let Some(inner) = rest.strip_suffix(')')
    {
        (prefix.trim(), Some(inner.trim()).filter(|s| !s.is_empty()))
    } else {
        (trimmed, None)
    };
    let is_local_op = matches!(
        base_op,
        "LoadOlderTranscriptPage" | "LoadTranscriptUntilSeq" | "SelectThreadAtSeq"
    );
    let is_remote_op = matches!(base_op, "LoadRemoteTranscriptPage" | "OpenRemoteThread");
    if !is_local_op && !is_remote_op {
        return false;
    }
    let pending_target = ctrl.prompt_rail.borrow().pending_jump_target.clone();
    let Some(target) = pending_target else {
        return false;
    };
    let matches_target = if is_local_op {
        target.host_id.is_none() && target_arg.is_none_or(|tid| target.thread_id == tid)
    } else {
        target
            .host_id
            .as_deref()
            .is_some_and(|hid| match target_arg {
                Some(arg) => {
                    if let Some((h, t)) = arg.split_once('/') {
                        hid == h && target.thread_id == t
                    } else {
                        target.thread_id == arg
                    }
                }
                None => true,
            })
    };
    if !matches_target {
        return false;
    }
    if super::coord_has_active_transcript_older(
        &ui.page_coordinator.borrow(),
        target.host_id.as_deref(),
        &target.thread_id,
    ) {
        return false;
    }
    clear_pending_rail_jump_for_target(ctrl, target.host_id.as_deref(), &target.thread_id)
}

/// Clears any pending prompt-rail loading indicator once the target item is resident in `ui.model`.
pub fn reconcile_pending_rail_jump(ui: &UiStore, ctrl: &MessageExtrasController) -> bool {
    let should_clear = {
        let rail = ctrl.prompt_rail.borrow();
        let Some(ref pending_item) = rail.pending_jump_item_id else {
            return false;
        };
        let Some(ref target) = rail.pending_jump_target else {
            return false;
        };
        let model = ui.model.borrow();
        match target.host_id.as_deref() {
            Some(hid) => model.active_remote_thread.as_ref().is_none_or(|r| {
                r.host_id != hid
                    || r.summary.thread_id != target.thread_id
                    || r.thread
                        .transcript
                        .iter()
                        .any(|it| it.id() == pending_item.as_str())
            }),
            None => model
                .threads
                .iter()
                .find(|t| t.id == target.thread_id)
                .or_else(|| {
                    model
                        .viewing_archived_thread
                        .as_ref()
                        .filter(|t| t.id == target.thread_id)
                })
                .is_none_or(|t| {
                    t.transcript
                        .iter()
                        .any(|it| it.id() == pending_item.as_str())
                }),
        }
    };
    if should_clear {
        let mut rail = ctrl.prompt_rail.borrow_mut();
        if let Some(item_id) = rail.pending_jump_item_id.take() {
            rail.active_anchor_id = Some(item_id);
        }
        rail.pending_jump_target = None;
        ctrl.bump_rail();
        true
    } else {
        false
    }
}

/// Renders the Prompt Anchor Rail into `shell/layout.rs` via [`crate::contracts::RailSlotPort`].
///
/// `P1-05` & `P2-02`: resolves active target identity & anchors strictly INSIDE `dynamic` while
/// explicitly subscribing to `active_target_rev`, `prompt_rail_rev`, `active_thread`, `rail_rev`,
/// and live transcript viewport telemetry so session switches (local <-> remote same ID, remote A
/// <-> remote B, remote resync/close) and transcript scrolls update immediately without resizing.
pub fn render_prompt_rail(
    cx: &FeatureCtx,
    ctrl: &Rc<MessageExtrasController>,
    host: &PromptRailHostContext,
) -> Option<AnyElement> {
    let cx_dyn = cx.clone();
    let ctrl_dyn = Rc::clone(ctrl);
    let host_dyn = host.clone();

    Some(
        dynamic(move || {
            let _ = ctrl_dyn.rail_rev.get();
            let _ = cx_dyn.store.signals.active_target_rev.get();
            let _ = cx_dyn.store.signals.prompt_rail_rev.get();
            let _ = cx_dyn.store.signals.active_thread.get();
            let _ = cx_dyn.store.signals.theme_mode.get();
            let vw = cx_dyn.store.signals.viewport_width.get();
            let vh = cx_dyn.store.signals.viewport_height.get();
            let content_w = cx_dyn.store.signals.main_content_width.get();
            let live_vp = read_live_transcript_viewport(&cx_dyn.store);

            let data = {
                let model = cx_dyn.store.model.borrow();
                resolve_prompt_rail_data(&model)
            };
            let Some(data) = data else {
                ctrl_dyn
                    .prompt_rail
                    .borrow_mut()
                    .reset_for_thread(String::new());
                return view().w(px(0.)).h(px(0.)).into_element();
            };

            let effective_vw = if vw.is_finite() && vw > 0.0 {
                vw
            } else {
                host_dyn.viewport_width
            };
            if !should_show_prompt_anchor_rail(
                data.anchors.len(),
                effective_vw,
                host_dyn.main_width,
            ) {
                return view().w(px(0.)).h(px(0.)).into_element();
            }

            let thread_key = match data.target.host_id.as_deref() {
                Some(h) => format!(
                    "remote:{h}:{}:{}",
                    data.target.shared_workspace_id.as_deref().unwrap_or(""),
                    data.target.thread_id
                ),
                None => format!("local:{}", data.target.thread_id),
            };
            ctrl_dyn
                .prompt_rail
                .borrow_mut()
                .reset_for_thread(thread_key);

            let theme = current_theme();
            let ui_font = px(extras_ui_font_px(&theme));

            let rail_height = (vh - 140.0).max(HIT);
            let (hovered_ix, window_focus, pending_id, manual_active_id) = {
                let rail = ctrl_dyn.prompt_rail.borrow();
                (
                    rail.hovered,
                    rail.window_focus,
                    rail.pending_jump_item_id.clone(),
                    rail.active_anchor_id.clone(),
                )
            };
            let active_id = resolve_active_prompt_anchor_for_viewport(
                &data,
                live_vp.as_ref(),
                manual_active_id.as_deref(),
            );

            let active_ix = active_id
                .as_deref()
                .and_then(|id| data.anchors.iter().position(|a| a.item_id == id));
            let first_loaded = first_loaded_anchor_index(&data.anchors, &data.thread)
                .unwrap_or_else(|| {
                    if data
                        .anchors
                        .first()
                        .is_some_and(|a| is_prompt_anchor_loaded(a, &data.thread))
                    {
                        0
                    } else {
                        data.anchors.len()
                    }
                });

            let focus_index = window_focus.or(active_ix);
            let layout = compute_compact_rail_layout(data.anchors.len(), rail_height, focus_index);
            let is_overflowing = layout.visible_range.len() < data.anchors.len();
            let row_hit_width = if hovered_ix.is_some() {
                WAVE_HIT_WIDTH
            } else {
                HIT
            };

            let pending_interaction_anchor_ix = data
                .thread
                .transcript
                .iter()
                .rev()
                .find_map(|item| match item {
                    TranscriptItem::Interaction { card, .. } if card.is_pending() => {
                        Some(item.id())
                    }
                    _ => None,
                })
                .and_then(|id| data.thread.find_transcript_item_index(id))
                .and_then(|ix| {
                    data.thread.transcript[..ix]
                        .iter()
                        .rev()
                        .find_map(|item| match item {
                            TranscriptItem::UserMessage { id, .. } => {
                                data.anchors.iter().position(|a| a.item_id == *id)
                            }
                            _ => None,
                        })
                });

            let total_anchors = data.anchors.len();
            let ctrl_esc = Rc::clone(&ctrl_dyn);
            let mut rail_el = view()
                .test_id("prompt-anchor-rail")
                .relative()
                .w(px(HIT))
                .h(px(rail_height))
                .on_key_down(move |ev: &KeyEvent| {
                    if ev.key.eq_ignore_ascii_case("escape")
                        && ctrl_esc.prompt_rail.borrow_mut().clear_hover()
                    {
                        ctrl_esc.bump_rail();
                    }
                });

            // Only attach wheel listener when overflowing so non-overflowing rails never intercept
            // normal transcript vertical scrolling (`WO-200 §5.4`).
            if is_overflowing {
                let ctrl_wh = Rc::clone(&ctrl_dyn);
                rail_el = rail_el.on_wheel(move |ev: &WheelEvent| {
                    let dy = ev.delta.points(px(20.0)).y.0;
                    if dy.abs() > 0.5 {
                        let step = if dy > 0.0 {
                            OVERFLOW_WHEEL_STEP
                        } else {
                            -OVERFLOW_WHEEL_STEP
                        };
                        if ctrl_wh.prompt_rail.borrow_mut().shift_window(
                            step,
                            total_anchors,
                            active_ix,
                        ) {
                            ctrl_wh.bump_rail();
                        }
                    }
                });
            }

            if layout.has_more_above {
                let cue_top = (layout.cluster_top - 12.0).max(0.0);
                let ctrl_up = Rc::clone(&ctrl_dyn);
                rail_el = rail_el.child(
                    view()
                        .test_id("prompt-anchor-more-above")
                        .absolute()
                        .right(px(0.))
                        .top(px(cue_top))
                        .w(px(HIT))
                        .h(px(10.))
                        .cursor_pointer()
                        .flex()
                        .flex_row()
                        .items_center()
                        .justify_end()
                        .gap(px(2.))
                        .on_press(move || {
                            if ctrl_up.prompt_rail.borrow_mut().shift_window(
                                -OVERFLOW_CLICK_STEP,
                                total_anchors,
                                active_ix,
                            ) {
                                ctrl_up.bump_rail();
                            }
                        })
                        .child(
                            view()
                                .size(px(2.))
                                .rounded_full()
                                .bg(theme.text_faint.opacity(0.55)),
                        )
                        .child(
                            view()
                                .size(px(2.))
                                .rounded_full()
                                .bg(theme.text_faint.opacity(0.55)),
                        )
                        .child(
                            view()
                                .size(px(2.))
                                .rounded_full()
                                .bg(theme.text_faint.opacity(0.55)),
                        ),
                );
            }

            let mut preview_slot: Option<CompactTickSlot> = None;
            for (slot_ix, slot) in layout.slots.iter().enumerate() {
                let anchor_ix = slot.anchor_index;
                let Some(anchor) = data.anchors.get(anchor_ix) else {
                    continue;
                };
                let is_loaded = anchor_ix >= first_loaded;
                let state = resolve_prompt_anchor_tick_state(
                    anchor,
                    is_loaded,
                    active_id.as_deref(),
                    pending_id.as_deref(),
                );
                let metrics = compute_wave_tick_metrics(anchor_ix, hovered_ix, state);
                let target_scale = metrics.scale_x();
                let anim_handle = ctrl_dyn.prompt_rail.borrow_mut().sync_slot_scale(
                    slot_ix,
                    target_scale,
                    theme.reduce_motion,
                );
                let bar_color = wave_tick_color(metrics, state, &theme);
                let has_pending = pending_interaction_anchor_ix == Some(anchor_ix);

                if hovered_ix == Some(anchor_ix) {
                    preview_slot = Some(slot.clone());
                }

                let ctrl_enter = Rc::clone(&ctrl_dyn);
                let ctrl_leave = Rc::clone(&ctrl_dyn);
                let cx_jump = cx_dyn.clone();
                let ctrl_jump = Rc::clone(&ctrl_dyn);
                let host_jump = host_dyn.clone();
                let target_jump = data.target.clone();
                let anchor_jump = anchor.clone();

                let mut bar = view()
                    .flex_shrink_0()
                    .w(px(TICK_WIDTH_WAVE_0))
                    .h(px(metrics.thickness))
                    .rounded_full()
                    .bg(bar_color)
                    .origin_right();
                if let Some(anim) = anim_handle {
                    bar = bar.bind_transform(TransformKind::ScaleX, &anim);
                } else {
                    bar = bar.scale_x(target_scale);
                }

                rail_el = rail_el.child(
                    view()
                        .test_id(&format!("prompt-anchor-tick-{anchor_ix}"))
                        .absolute()
                        .right(px(0.))
                        .top(px(slot.row_top))
                        .w(px(row_hit_width))
                        .h(px(slot.row_height))
                        .cursor_pointer()
                        .flex()
                        .flex_row()
                        .items_center()
                        .justify_end()
                        .gap(px(4.))
                        .on_mouse_enter(move |_: &MouseEvent| {
                            if ctrl_enter.prompt_rail.borrow_mut().hover_tick(
                                anchor_ix,
                                true,
                                total_anchors,
                                active_ix,
                            ) {
                                ctrl_enter.bump_rail();
                            }
                        })
                        .on_mouse_leave(move |_: &MouseEvent| {
                            if ctrl_leave.prompt_rail.borrow_mut().hover_tick(
                                anchor_ix,
                                false,
                                total_anchors,
                                active_ix,
                            ) {
                                ctrl_leave.bump_rail();
                            }
                        })
                        .on_press(move || {
                            let _ = dispatch_prompt_anchor_jump(
                                &cx_jump,
                                &ctrl_jump,
                                &host_jump,
                                target_jump.clone(),
                                &anchor_jump,
                                is_loaded,
                            );
                        })
                        .when(has_pending, |el| {
                            el.child(
                                view()
                                    .flex_shrink_0()
                                    .size(px(4.))
                                    .rounded_full()
                                    .bg(theme.caution),
                            )
                        })
                        .child(bar),
                );
            }

            if layout.has_more_below {
                let cue_top = (layout.cluster_top + layout.cluster_height + 2.0)
                    .min((rail_height - 10.0).max(0.0));
                let ctrl_down = Rc::clone(&ctrl_dyn);
                rail_el = rail_el.child(
                    view()
                        .test_id("prompt-anchor-more-below")
                        .absolute()
                        .right(px(0.))
                        .top(px(cue_top))
                        .w(px(HIT))
                        .h(px(10.))
                        .cursor_pointer()
                        .flex()
                        .flex_row()
                        .items_center()
                        .justify_end()
                        .gap(px(2.))
                        .on_press(move || {
                            if ctrl_down.prompt_rail.borrow_mut().shift_window(
                                OVERFLOW_CLICK_STEP,
                                total_anchors,
                                active_ix,
                            ) {
                                ctrl_down.bump_rail();
                            }
                        })
                        .child(
                            view()
                                .size(px(2.))
                                .rounded_full()
                                .bg(theme.text_faint.opacity(0.55)),
                        )
                        .child(
                            view()
                                .size(px(2.))
                                .rounded_full()
                                .bg(theme.text_faint.opacity(0.55)),
                        )
                        .child(
                            view()
                                .size(px(2.))
                                .rounded_full()
                                .bg(theme.text_faint.opacity(0.55)),
                        ),
                );
            }

            if let Some(slot) = preview_slot
                && let Some(anchor) = data.anchors.get(slot.anchor_index)
            {
                let anchor_ix = slot.anchor_index;
                let is_loaded = anchor_ix >= first_loaded;
                let state = resolve_prompt_anchor_tick_state(
                    anchor,
                    is_loaded,
                    active_id.as_deref(),
                    pending_id.as_deref(),
                );
                let card_h = PROMPT_RAIL_PREVIEW_ESTIMATED_HEIGHT.min(rail_height);
                let top = clamp_preview_card_top(
                    slot.center_y + 12.0,
                    card_h,
                    rail_height + 24.0,
                    PROMPT_RAIL_PREVIEW_MARGIN,
                ) - 12.0;
                let badge_color = match state {
                    PromptAnchorTickState::LoadingTarget => theme.signal_running_ink,
                    PromptAnchorTickState::Active => theme.brand,
                    PromptAnchorTickState::Unloaded => theme.caution,
                    PromptAnchorTickState::Loaded => theme.text_faint,
                };
                let preview_text = if anchor.prompt_preview.trim().is_empty() {
                    "（无文本提问）".to_owned()
                } else {
                    anchor.prompt_preview.clone()
                };

                let ctrl_pe = Rc::clone(&ctrl_dyn);
                let ctrl_pl = Rc::clone(&ctrl_dyn);
                let cx_pj = cx_dyn.clone();
                let ctrl_pj = Rc::clone(&ctrl_dyn);
                let host_pj = host_dyn.clone();
                let target_pj = data.target.clone();
                let anchor_pj = anchor.clone();

                rail_el = rail_el.child(
                    view()
                        .test_id(&format!("prompt-anchor-preview-{anchor_ix}"))
                        .absolute()
                        .right(px(WAVE_HIT_WIDTH))
                        .top(px(top))
                        .pr(px(PREVIEW_BRIDGE_GAP))
                        .on_mouse_enter(move |_: &MouseEvent| {
                            if ctrl_pe
                                .prompt_rail
                                .borrow_mut()
                                .hover_preview(anchor_ix, true)
                            {
                                ctrl_pe.bump_rail();
                            }
                        })
                        .on_mouse_leave(move |_: &MouseEvent| {
                            if ctrl_pl
                                .prompt_rail
                                .borrow_mut()
                                .hover_preview(anchor_ix, false)
                            {
                                ctrl_pl.bump_rail();
                            }
                        })
                        .child(
                            view()
                                .test_id(&format!("prompt-choose-{anchor_ix}"))
                                .w(px(PROMPT_RAIL_PREVIEW_WIDTH))
                                .max_h(px(rail_height.min(136.0)))
                                .px(px(12.))
                                .py(px(10.))
                                .rounded(theme.r_shell)
                                .bg(theme.floating)
                                .border_1()
                                .border_color(theme.line_strong)
                                .shadow(theme.sh_floating.clone())
                                .cursor_pointer()
                                .flex()
                                .flex_col()
                                .gap(px(6.))
                                .on_press(move || {
                                    let _ = dispatch_prompt_anchor_jump(
                                        &cx_pj,
                                        &ctrl_pj,
                                        &host_pj,
                                        target_pj.clone(),
                                        &anchor_pj,
                                        is_loaded,
                                    );
                                })
                                .child(
                                    view()
                                        .flex()
                                        .flex_row()
                                        .items_center()
                                        .justify_between()
                                        .gap(px(8.))
                                        .child(
                                            view()
                                                .flex()
                                                .flex_row()
                                                .items_center()
                                                .gap(px(6.))
                                                .child(
                                                    text(SharedString::from(format!(
                                                        "#{}",
                                                        anchor.turn_index
                                                    )))
                                                    .text_size(ui_font)
                                                    .font_weight(FontWeight::SEMIBOLD)
                                                    .text_color(theme.brand),
                                                )
                                                .child(
                                                    text(SharedString::from(
                                                        anchor.timestamp.clone(),
                                                    ))
                                                    .text_size(ui_font)
                                                    .text_color(theme.text_muted),
                                                ),
                                        )
                                        .child(
                                            text(state.badge_label())
                                                .text_size(ui_font)
                                                .text_color(badge_color),
                                        ),
                                )
                                .child(
                                    text(SharedString::from(preview_text))
                                        .text_size(ui_font)
                                        .text_color(theme.text),
                                ),
                        ),
                );
            }

            let right_inset = rail_right(host_dyn.main_width, content_w);
            view()
                .test_id("prompt-anchor-rail-host")
                .absolute()
                .right(px(right_inset))
                .top(px(12.))
                .w(px(HIT))
                .h(px(rail_height))
                .child(rail_el)
                .into_element()
        })
        .into_element(),
    )
}
