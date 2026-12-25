//! Floating optical glass composer dock & centered empty-state editor (`WO-208`).
//!
//! Architecture & safety invariants:
//! - Mounted ONCE by `shell/layout.rs`; fine-grained internal `dynamic`/`computed` scopes isolate
//!   the top cap, chip tray, ghost preview, popovers, and usage strip so unrelated `sidebar_rev`,
//!   `workspace_rev`, `settings_rev`, or `usage_rev` bumps NEVER remount `<Input>` or disrupt
//!   Chinese IME composition, selection, caret, or focus!
//! - Uses frozen `glass(GlassRole::Dock, ...)` material tokens, dynamic placeholders (running/queued
//!   with macOS `Cmd` vs non-macOS `Ctrl` copy), 32x32 minimalist bottom icon buttons (`WO-016`),
//!   collapsible execution plan bar, Scheme A top dock cap (`DockCapKind`), and >= 15px UI typography.

use std::rc::Rc;
use std::time::{Duration, Instant};

use nsh_core::element::input;
use nsh_core::keymap::When;
use nsh_core::prelude::*;
use workbench_core::command::UiCommand;
use workbench_core::model::{
    AgyPlanStepStatus, ComposerEnterAction, DraftPayload, HarnessKind, agy_mode_label,
    decide_composer_enter_action,
};
use workbench_core::theme::{SignalPriority, ThemeMode};

use crate::contracts::{
    DraftMutation, DraftSubmitSource, DraftTarget, DraggedThreadRef, FeatureCtx, GhostPresentKey,
    ReviewSubTab, RightPanelRoute, SendDraftPayload, UiIntent,
};
use crate::store::{UiStore, select_composer_agy_mode};
use crate::theme::{GlassRole, NshTheme, current_theme, glass, with_neutral_focus};
use crate::window::mica_enabled;

use super::attachments::{
    handle_composer_paste_event, handle_dropped_thread_ref, handle_external_file_uris,
    render_annotation_shelf, render_composer_chip_tray, render_remote_create_verification_banner,
    resolve_attachments_root, thread_ref_can_drop,
};
use super::mention::{
    accept_mention_item, close_mention_menu, move_mention_selection, render_mention_popover,
    update_mention_trigger_from_draft,
};
use super::popovers::{
    ComposerPopoverKind, active_staged_local_codex_permission_mode, render_active_toolbar_popover,
    render_dangerous_permission_confirm, toggle_composer_popover,
};
use super::prediction::{
    PredictionInput, accept_ghost_tab_with, begin_ghost_present_frame, build_ghost_canvas_painter,
    can_accept_ghost_tab, measure_ghost_text_width, plan_ghost_with_measure,
};
use super::preflight::submit_with_preflight;
use super::queue::{
    dispatch_all_queued_for_owner, dispatch_queued_item_now, edit_queued_item_in_composer,
    queue_owner_key, remove_queued_item_for_composer, resume_queue_for_owner,
};
use super::slash::{
    accept_slash_item, close_slash_menu, move_slash_selection, render_slash_popover,
    render_slash_template_modal, update_slash_trigger_from_draft,
};
use super::state::{
    ComposerRuntime, MountedComposerSignals, has_blocking_modal_overlay, runtime_for_store,
};
use super::usage_bar::{render_composer_usage_bar, render_usage_detail_popover};

/// Fixed 32x32 square button size shared across minimalist bottom toolbar icons (`WO-016`).
pub const COMPOSER_ICON_BTN_SIZE: f32 = 32.0;

/// Default placeholder when idle with no queued messages.
pub const COMPOSER_PLACEHOLDER_DEFAULT: &str = "输入任务或指令…";
/// Placeholder while active thread is running with an empty queue.
pub const COMPOSER_PLACEHOLDER_RUNNING: &str = "任务运行中，Enter 加入排队…";
/// Placeholder when active thread has queued messages.
#[cfg(target_os = "macos")]
pub const COMPOSER_PLACEHOLDER_QUEUED: &str = "Cmd+Enter 继续排队，点击顶盖管理队列";
#[cfg(not(target_os = "macos"))]
pub const COMPOSER_PLACEHOLDER_QUEUED: &str = "Ctrl+Enter 继续排队，点击顶盖管理队列";

/// Computes dynamic composer placeholder copy matching running & queue state (`WO-014`).
pub const fn build_composer_placeholder(is_running: bool, queued_count: usize) -> &'static str {
    if queued_count > 0 {
        COMPOSER_PLACEHOLDER_QUEUED
    } else if is_running {
        COMPOSER_PLACEHOLDER_RUNNING
    } else {
        COMPOSER_PLACEHOLDER_DEFAULT
    }
}

/// Visual mode of the unified dock top cap (`WO-104`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DockCapKind {
    Hidden,
    WaitingUser,
    Running,
    QueuedIdle,
}

/// Pure projection of the dock top status cap.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DockCapState {
    pub kind: DockCapKind,
    pub status_text: String,
    pub queued_count: usize,
    pub show_go_pending: bool,
    pub show_stop: bool,
    pub show_queue_toggle: bool,
}

/// Formats elapsed turn runtime for the dock stopwatch (`12s` / `1m 05s`).
pub fn format_elapsed_stopwatch(elapsed_secs: u64) -> String {
    if elapsed_secs < 60 {
        format!("{elapsed_secs}s")
    } else {
        format!("{}m {:02}s", elapsed_secs / 60, elapsed_secs % 60)
    }
}

/// Projects active-turn running/waiting status and queue count into [`DockCapState`].
pub fn compute_dock_cap_state(
    is_empty_state: bool,
    is_running: bool,
    has_pending_interaction: bool,
    elapsed_secs: u64,
    queued_count: usize,
) -> DockCapState {
    if is_empty_state {
        return DockCapState {
            kind: DockCapKind::Hidden,
            status_text: String::new(),
            queued_count: 0,
            show_go_pending: false,
            show_stop: false,
            show_queue_toggle: false,
        };
    }
    if has_pending_interaction {
        return DockCapState {
            kind: DockCapKind::WaitingUser,
            status_text: format!("等待确认 · {}", format_elapsed_stopwatch(elapsed_secs)),
            queued_count,
            show_go_pending: true,
            show_stop: is_running,
            show_queue_toggle: queued_count > 0,
        };
    }
    if is_running {
        return DockCapState {
            kind: DockCapKind::Running,
            status_text: format!("工作中… {}", format_elapsed_stopwatch(elapsed_secs)),
            queued_count,
            show_go_pending: false,
            show_stop: true,
            show_queue_toggle: queued_count > 0,
        };
    }
    if queued_count > 0 {
        return DockCapState {
            kind: DockCapKind::QueuedIdle,
            status_text: format!("队列待发送 ({queued_count})"),
            queued_count,
            show_go_pending: false,
            show_stop: false,
            show_queue_toggle: true,
        };
    }
    DockCapState {
        kind: DockCapKind::Hidden,
        status_text: String::new(),
        queued_count: 0,
        show_go_pending: false,
        show_stop: false,
        show_queue_toggle: false,
    }
}

/// Snapshot of active composer target metadata used to build [`SendDraftPayload`].
#[derive(Debug, Clone)]
pub struct ActiveComposerTarget {
    pub workspace_id: String,
    pub thread_id: Option<String>,
    pub remote_host_id: Option<String>,
    pub remote_shared_workspace_id: Option<String>,
    pub draft_owner: Option<String>,
    pub draft: DraftPayload,
    pub harness: HarnessKind,
    pub model_id: Option<String>,
    pub thinking_level: Option<workbench_core::model::ThinkingLevel>,
    pub is_remote: bool,
    pub is_archived: bool,
    pub is_running: bool,
    pub has_pending_interaction: bool,
}

/// Reads the current composer target snapshot from `UiStore` without subscribing to per-token signals.
pub fn snapshot_active_composer_target(
    store: &UiStore,
    runtime: &ComposerRuntime,
) -> ActiveComposerTarget {
    let model = store.model.borrow();
    let is_archived = model.viewing_archived_thread.is_some();
    let is_remote = model.is_remote_composer_target();
    let draft_owner = model.active_composer_draft_key();
    let draft = model.draft_payload_for(draft_owner.as_deref());
    let harness = model.active_harness();
    let (override_model, override_thinking) = {
        let st = runtime.state.borrow();
        (
            st.draft_model_overrides.get(&draft.draft_key).cloned(),
            st.draft_thinking_overrides.get(&draft.draft_key).copied(),
        )
    };
    let model_id = override_model
        .or_else(|| {
            model
                .active_display_thread()
                .and_then(|t| t.model_id.clone())
                .filter(|id| !id.trim().is_empty())
        })
        .or_else(|| model.active_selected_model().map(|m| m.id));
    let thinking_level = Some(
        override_thinking
            .or_else(|| model.active_display_thread().and_then(|t| t.thinking_level))
            .unwrap_or_else(|| model.active_thinking_level()),
    );

    let (
        workspace_id,
        thread_id,
        remote_host_id,
        remote_shared_workspace_id,
        is_running,
        has_pending,
    ) = if let Some(ref remote_thread) = model.active_remote_thread {
        (
            remote_thread.shared_workspace_id.clone(),
            Some(remote_thread.summary.thread_id.clone()),
            Some(remote_thread.host_id.clone()),
            Some(remote_thread.shared_workspace_id.clone()),
            remote_thread.summary.state.is_running(),
            !remote_thread.thread.pending_interactions.is_empty(),
        )
    } else if let Some(ref remote_new) = model.remote_new_thread_draft {
        (
            remote_new.shared_workspace_id.clone(),
            None,
            Some(remote_new.host_id.clone()),
            Some(remote_new.shared_workspace_id.clone()),
            false,
            false,
        )
    } else if let Some(active) = model.active_thread() {
        (
            active.workspace_id.clone(),
            Some(active.id.clone()),
            None,
            None,
            active.state.is_running(),
            !active.pending_interactions.is_empty(),
        )
    } else {
        (
            model.active_workspace_id.clone(),
            None,
            None,
            None,
            false,
            false,
        )
    };

    ActiveComposerTarget {
        workspace_id,
        thread_id,
        remote_host_id,
        remote_shared_workspace_id,
        draft_owner,
        draft,
        harness,
        model_id,
        thinking_level,
        is_remote,
        is_archived,
        is_running,
        has_pending_interaction: has_pending,
    }
}

/// Builds a complete immutable [`SendDraftPayload`] from the active composer draft (combining any
/// confirmed `/` chip cleanly with body text).
pub fn build_active_send_payload(
    store: &UiStore,
    runtime: &ComposerRuntime,
    submit_source: DraftSubmitSource,
) -> Option<SendDraftPayload> {
    let target = snapshot_active_composer_target(store, runtime);
    if target.is_archived {
        return None;
    }
    let confirmed_slash = runtime
        .state
        .borrow()
        .confirmed_slash_by_draft
        .get(&target.draft.draft_key)
        .cloned();
    let content = match confirmed_slash {
        Some(cmd) => cmd.compose_submit_text_for_harness(target.harness, &target.draft.text),
        None => target.draft.text.clone(),
    };
    let has_content = !content.trim().is_empty()
        || !target.draft.annotations.is_empty()
        || !target.draft.images.is_empty()
        || !target.draft.files.is_empty();
    if !has_content {
        return None;
    }
    let request_next_prompts = store.preferences.get_untracked().prompt_prediction_enabled;

    Some(SendDraftPayload {
        workspace_id: target.workspace_id,
        thread_id: target.thread_id,
        remote_host_id: target.remote_host_id,
        remote_shared_workspace_id: target.remote_shared_workspace_id,
        content,
        harness: target.harness,
        model_id: target.model_id,
        thinking_level: target.thinking_level,
        references: target.draft.references,
        annotations: target.draft.annotations,
        images: target.draft.images,
        files: target.draft.files,
        request_next_prompts,
        draft_key: target.draft.draft_key,
        draft_version: target.draft.version,
        submit_source,
    })
}

/// Submission routing mode aligned with GPUI baseline `ComposerSubmitMode` (`WO-134`, `P1-5`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ComposerSubmitMode {
    /// Normal Enter: queue when active thread is running, direct send when idle.
    Normal,
    /// Explicit "加入排队": enqueue when bound to a thread, else direct send.
    ForceQueue,
    /// Secondary Enter (`Ctrl/Cmd+Enter`): bypass running queue and directly send/steer (`WO-134`).
    BypassQueueDirectSend,
}

/// Secondary Enter (`Ctrl/Cmd+Enter`) decision matching GPUI baseline (`WO-134`, `P1-5`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SecondaryEnterAction {
    DirectSendDraft,
    SendAllQueued,
    Noop,
}

/// Pure decision function for `Ctrl/Cmd+Enter` (`WO-134`, `P1-5`).
pub const fn decide_secondary_enter_action(
    has_draft: bool,
    has_queued: bool,
) -> SecondaryEnterAction {
    if has_draft {
        SecondaryEnterAction::DirectSendDraft
    } else if has_queued {
        SecondaryEnterAction::SendAllQueued
    } else {
        SecondaryEnterAction::Noop
    }
}

/// Derives the edited UTF-16 caret offset from `(prev_text, next_text, prev_selection)` so
/// `/` and `@` triggers activate immediately on NSH's `ChangeText` BEFORE `SelectionChange`
/// arrives (`P1-1`).
pub fn estimate_post_edit_cursor_utf16(
    prev_text: &str,
    next_text: &str,
    prev_selection: Selection,
) -> u32 {
    let prev_u16: Vec<u16> = prev_text.encode_utf16().collect();
    let next_u16: Vec<u16> = next_text.encode_utf16().collect();
    if prev_u16 == next_u16 {
        return prev_selection.end.min(next_u16.len() as u32);
    }
    let mut prefix = 0usize;
    let min_len = prev_u16.len().min(next_u16.len());
    while prefix < min_len && prev_u16[prefix] == next_u16[prefix] {
        prefix += 1;
    }
    let mut suffix = 0usize;
    while suffix < (min_len - prefix)
        && prev_u16[prev_u16.len() - 1 - suffix] == next_u16[next_u16.len() - 1 - suffix]
    {
        suffix += 1;
    }
    let caret = next_u16.len().saturating_sub(suffix);
    caret.min(u32::MAX as usize) as u32
}

/// Handles native `<Input>` `ChangeText` (`P1-1`): derives the post-edit caret before NSH's
/// subsequent `SelectionChange`, writes `MutateDraft::SetText`, updates `/` & `@` triggers, and
/// refreshes the ghost prediction plan.
pub fn handle_composer_text_change(cx: &FeatureCtx, runtime: &ComposerRuntime, next_text: &str) {
    if *cx.store.shutdown_closing.borrow() {
        return;
    }
    let (target, draft_key, prev_store_text) = {
        let model = cx.store.model.borrow();
        let owner = model.active_composer_draft_key();
        let prev = model.draft_for(owner.as_deref()).to_owned();
        let dk = owner.clone().unwrap_or_default();
        let target = match owner {
            None => DraftTarget::LocalNewThread,
            Some(o) => DraftTarget::Thread(o),
        };
        (target, dk, prev)
    };
    let cursor_u16 = {
        let mut st = runtime.state.borrow_mut();
        let prev_text = st
            .last_observed_draft_text
            .get(&draft_key)
            .cloned()
            .unwrap_or(prev_store_text);
        let estimated = estimate_post_edit_cursor_utf16(&prev_text, next_text, st.selection);
        st.selection = Selection {
            start: estimated,
            end: estimated,
        };
        st.last_observed_draft_text
            .insert(draft_key, next_text.to_owned());
        st.consumed_ghost_key = None;
        st.local_notice = None;
        estimated
    };
    cx.dispatch(UiIntent::MutateDraft {
        target_owner: target.into_target_owner(),
        expected_version: None,
        mutation: DraftMutation::SetText(next_text.to_owned()),
    });
    update_slash_trigger_from_draft(&cx.store, runtime, next_text, cursor_u16);
    if !runtime.state.borrow().slash_overlay.open {
        update_mention_trigger_from_draft(&cx.store, runtime, next_text, cursor_u16);
    }
    refresh_ghost_plan_for_active_draft(&cx.store, runtime, 0);
}

/// Handles native `<Input>` `SelectionChange` (`P1-1`): updates selection, invalidates ghost
/// geometry, and synchronously recomputes `/` & `@` triggers against `(draft, sel.end)` so moving
/// the caret into or out of a trigger span opens/updates/closes overlays accurately.
pub fn handle_composer_selection_change(
    cx: &FeatureCtx,
    runtime: &ComposerRuntime,
    sel: Selection,
) {
    {
        let mut st = runtime.state.borrow_mut();
        st.selection = sel;
        st.bump_layout_rev();
    }
    let current_text = {
        let model = cx.store.model.borrow();
        let owner = model.active_composer_draft_key();
        model.draft_for(owner.as_deref()).to_owned()
    };
    update_slash_trigger_from_draft(&cx.store, runtime, &current_text, sel.end);
    if !runtime.state.borrow().slash_overlay.open {
        update_mention_trigger_from_draft(&cx.store, runtime, &current_text, sel.end);
    }
    refresh_ghost_plan_for_active_draft(&cx.store, runtime, 0);
}

/// Returns whether the active composer draft carries any submittable content (`P1-5`, `P2-11`).
pub fn has_submittable_active_draft(store: &UiStore, runtime: &ComposerRuntime) -> bool {
    let target = snapshot_active_composer_target(store, runtime);
    if target.is_archived {
        return false;
    }
    let has_slash = runtime
        .state
        .borrow()
        .confirmed_slash_by_draft
        .contains_key(&target.draft.draft_key);
    !target.draft.text.trim().is_empty()
        || !target.draft.annotations.is_empty()
        || !target.draft.images.is_empty()
        || !target.draft.files.is_empty()
        || !target.draft.references.is_empty()
        || has_slash
}

/// Triggers composer submission according to [`ComposerSubmitMode`] (`P1-5`, `P2-10`).
pub fn trigger_composer_submit_with_mode(
    cx: &FeatureCtx,
    runtime: &ComposerRuntime,
    mode: ComposerSubmitMode,
) {
    if *cx.store.shutdown_closing.borrow() {
        return;
    }
    let target = snapshot_active_composer_target(&cx.store, runtime);
    if target.is_archived {
        return;
    }
    if target.is_remote && !target.draft.images.is_empty() {
        runtime.state.borrow_mut().local_notice = Some((
            true,
            "远端暂不支持发送图片，请先移除图片后再发送".to_owned(),
        ));
        runtime.bump_local();
        return;
    }

    let has_thread = target
        .thread_id
        .as_deref()
        .is_some_and(|t| !t.trim().is_empty());
    let should_queue = match mode {
        ComposerSubmitMode::Normal => target.is_running && has_thread,
        ComposerSubmitMode::ForceQueue => has_thread,
        ComposerSubmitMode::BypassQueueDirectSend => false,
    };

    let source = if should_queue {
        DraftSubmitSource::Queued {
            queue_item_id: String::new(),
        }
    } else if mode == ComposerSubmitMode::BypassQueueDirectSend && target.is_running {
        DraftSubmitSource::Steer
    } else {
        DraftSubmitSource::Direct
    };
    let Some(payload) = build_active_send_payload(&cx.store, runtime, source) else {
        return;
    };

    if should_queue {
        // P1-03 / P1-05: `enqueue_draft_for_composer` captures the confirmed slash chip and scoped
        // overrides into the `QueuedDraftItem` snapshot and clears them ONLY after enqueue succeeds.
        cx.dispatch(UiIntent::QueueDraft(payload));
    } else {
        // P2-10 / P1-05: `submit_with_preflight` clears `confirmed_slash_by_draft` and scoped
        // overrides strictly AFTER parent-layer handoff (`Accepted | QueuedBackpressure`)!
        let _ = submit_with_preflight(&cx.store, runtime, payload, None);
    }
}

/// Triggers either direct send (via unified `preflight::submit_with_preflight`) or queue enqueue
/// (via `UiIntent::QueueDraft`) depending on `force_queue` and active turn run state.
pub fn trigger_composer_submit(cx: &FeatureCtx, runtime: &ComposerRuntime, force_queue: bool) {
    let mode = if force_queue {
        ComposerSubmitMode::ForceQueue
    } else {
        ComposerSubmitMode::Normal
    };
    trigger_composer_submit_with_mode(cx, runtime, mode);
}

/// Handles secondary Enter (`Ctrl+Enter` / `Cmd+Enter`) matching GPUI `WO-134` (`P1-5`):
/// - Blocked / consumed without submitting whenever IME, `/`, `@`, toolbar popover, template
///   modal, dangerous confirm, or any global blocking modal is open;
/// - When draft has submittable content -> bypasses queue and immediately sends/steers;
/// - When draft is empty and queue is non-empty -> sends/steers all queued items;
/// - Otherwise no-op.
pub fn handle_secondary_enter_action(cx: &FeatureCtx, runtime: &ComposerRuntime) -> bool {
    if *cx.store.shutdown_closing.borrow() || has_blocking_modal_overlay(&cx.store) {
        return false;
    }
    {
        let st = runtime.state.borrow();
        if st.composing
            || st.slash_overlay.open
            || st.mention_overlay.open
            || st.open_popover.is_some()
            || st.slash_template_modal.open
            || st.pending_dangerous_permission.is_some()
        {
            return false;
        }
    }

    let target = snapshot_active_composer_target(&cx.store, runtime);
    if target.is_archived {
        return false;
    }
    let has_draft = has_submittable_active_draft(&cx.store, runtime);
    let owner_key = target
        .thread_id
        .as_deref()
        .map(|tid| queue_owner_key(target.remote_host_id.as_deref(), tid))
        .unwrap_or_default();
    let has_queued = !owner_key.is_empty() && runtime.state.borrow().queue.len_for(&owner_key) > 0;

    match decide_secondary_enter_action(has_draft, has_queued) {
        SecondaryEnterAction::DirectSendDraft => {
            trigger_composer_submit_with_mode(
                cx,
                runtime,
                ComposerSubmitMode::BypassQueueDirectSend,
            );
            true
        }
        SecondaryEnterAction::SendAllQueued => {
            let _ = dispatch_all_queued_for_owner(&cx.store, runtime, &owner_key);
            true
        }
        SecondaryEnterAction::Noop => false,
    }
}

/// Recomputes the active ghost-text prediction layout plan for the current draft, registering it
/// as **pending** (NOT presented) inside `GhostPresentTracker` (`Prep-E`).
pub fn refresh_ghost_plan_for_active_draft(
    store: &UiStore,
    runtime: &ComposerRuntime,
    step: isize,
) {
    if !store.preferences.get_untracked().prompt_prediction_enabled {
        let mut st = runtime.state.borrow_mut();
        st.active_ghost_plan = None;
        st.pending_ghost_frame = None;
        drop(st);
        runtime.bump_ghost();
        return;
    }

    let (owner_key, draft_text, draft_version) = {
        let model = store.model.borrow();
        let owner = model.active_composer_draft_key();
        let payload = model.draft_payload_for(owner.as_deref());
        (payload.draft_key, payload.text, payload.version)
    };

    let theme = current_theme();
    let ui_font_px = theme.typo.ui_size.max(15.0);
    let line_height = px((ui_font_px * 1.45).round().max(22.0));
    let font_css = format!("400 {ui_font_px:.0}px {}", theme.fonts.ui_stack);

    let mut st = runtime.state.borrow_mut();
    let gate = PredictionInput {
        focused: st.focused,
        owner_matches: true,
        composing: st.composing,
        popup: st.open_popover.is_some()
            || st.slash_template_modal.open
            || st.pending_dangerous_permission.is_some(),
        mention: st.mention_overlay.open,
        slash: st.slash_overlay.open,
        single_caret: PredictionInput::single_caret_selection(st.selection),
        at_end: PredictionInput::is_caret_at_utf16_end(&draft_text, st.selection),
    };

    if !gate.can_show() {
        st.active_ghost_plan = None;
        st.pending_ghost_frame = None;
        st.ghost_tracker.invalidate_owner(&owner_key);
        drop(st);
        runtime.bump_ghost();
        return;
    }

    let Some(sugg) = st.predictions.suggestion(&owner_key, &draft_text, step) else {
        st.active_ghost_plan = None;
        st.pending_ghost_frame = None;
        st.ghost_tracker.invalidate_owner(&owner_key);
        drop(st);
        runtime.bump_ghost();
        return;
    };

    let key = GhostPresentKey {
        owner: owner_key.clone(),
        draft_rev: draft_version,
        round: sugg.round,
        candidate_index: sugg.index,
        selection_utf16: st.selection.end as usize,
        layout_rev: st.layout_rev,
    };

    let switch_w = if sugg.total > 1 {
        let label = format!("{}/{} ›", sugg.index + 1, sugg.total);
        px(measure_ghost_text_width(&font_css, ui_font_px, &label).0 + 12.0)
    } else {
        px(0.)
    };

    let caret = st.caret_bounds;
    let clip = st.editor_clip_bounds;
    let plan = plan_ghost_with_measure(
        key,
        caret,
        clip,
        &sugg.suffix,
        line_height,
        switch_w,
        sugg.index,
        sugg.total,
        |seg| measure_ghost_text_width(&font_css, ui_font_px, seg),
    );

    if let Some(plan) = plan {
        let window_id = st.window_id.clone();
        // Borrow fields cleanly to mark pending & capture current `invalidation_generation` (`Prep-E`).
        let mut next_frame = st.next_ghost_frame_id;
        let pending_frame =
            begin_ghost_present_frame(&mut st.ghost_tracker, &mut next_frame, &window_id, &plan);
        st.next_ghost_frame_id = next_frame;
        st.pending_ghost_frame = Some(pending_frame);
        st.active_ghost_plan = Some(plan);
        // NOTE: Real platform compositor Present producer remains verified on hardware in 202/216;
        // do NOT treat `mark_candidate_pending` or `after_render` as confirmed Present!
    } else {
        st.active_ghost_plan = None;
        st.pending_ghost_frame = None;
        st.ghost_tracker.invalidate_owner(&owner_key);
    }

    drop(st);
    runtime.bump_ghost();
}

/// Mounts the bottom floating composer dock ONCE inside `shell/layout.rs` (`WO-208`).
pub fn mount(cx: FeatureCtx) -> AnyElement {
    let runtime = runtime_for_store(&cx.store);

    // Local fine-grained signals owned by this single mount (never rebuilt on unrelated domain rev).
    let local_rev = signal(0_u64);
    let ghost_rev = signal(0_u64);
    let prediction_rev = signal(0_u64);
    let queue_rev = signal(0_u64);
    let overlay_local_rev = signal(0_u64);
    let stopwatch_tick = signal(0_u64);

    *runtime.mounted_signals.borrow_mut() = Some(MountedComposerSignals {
        local_rev,
        ghost_rev,
        prediction_rev,
        queue_rev,
        overlay_local_rev,
    });

    // Native `<Input>` handle registered for `ShellFocusRegion::Composer` F6 focus & atomic `insert_text`.
    let input_ref = element_ref();
    let mount_gen = {
        let mut st = runtime.state.borrow_mut();
        st.focus_handle.generation = st.focus_handle.generation.saturating_add(1);
        st.focus_handle.input_ref = Some(input_ref.clone());
        st.focus_handle.generation
    };
    {
        let rt_clean = Rc::clone(&runtime);
        cleanup(move || {
            let mut st = rt_clean.state.borrow_mut();
            if st.focus_handle.generation == mount_gen {
                st.focus_handle.input_ref = None;
                st.invalidate_ghost_on_window_blur();
            }
            *rt_clean.mounted_signals.borrow_mut() = None;
        });
    }

    // Prep-E: observe workbench window active changes and synchronously invalidate ghosts + layout_rev.
    {
        let store_win = Rc::clone(&cx.store);
        let rt_win = Rc::clone(&runtime);
        effect(move || {
            let active = store_win.signals.workbench_window_active.get();
            rt_win.state.borrow_mut().set_window_active(active);
            rt_win.bump_ghost();
        });
    }

    // P2-R2-3: lightweight prediction-cache refresh effect (`NextPromptsReady` / tail updates)
    // that recomputes the active ghost plan without waiting for an extra keystroke.
    {
        let store_pred = Rc::clone(&cx.store);
        let rt_pred = Rc::clone(&runtime);
        effect(move || {
            let rev = prediction_rev.get();
            if rev == 0 {
                return;
            }
            refresh_ghost_plan_for_active_draft(&store_pred, &rt_pred, 0);
        });
    }

    // Live 1s stopwatch tick ONLY while the active thread is genuinely running (zero idle ticks).
    {
        let store_sw = Rc::clone(&cx.store);
        effect(move || {
            let _ = store_sw.signals.composer_rev.get();
            let _ = store_sw.signals.active_thread.get();
            let running = {
                let model = store_sw.model.borrow();
                model
                    .active_display_thread()
                    .is_some_and(|t| t.state.is_running())
            };
            if !running {
                return;
            }
            spawn(async move {
                loop {
                    timer(Duration::from_secs(1)).await;
                    let next = stopwatch_tick.get_untracked().saturating_add(1);
                    stopwatch_tick.set(next);
                }
            });
        });
    }

    // Conditional window-scoped keyboard bindings (`DECISION-MEMO §3.2`, IME-safe, auto-unbound).
    install_conditional_composer_keys(&cx, &runtime, &input_ref, ghost_rev, overlay_local_rev);

    // 1. Overlays host above dock (`/` popover, `@` popover, 5 toolbar popovers, usage popover, template modal).
    let overlays_host = {
        let cx_ov = cx.clone();
        let rt_ov = Rc::clone(&runtime);
        dynamic(move || {
            let _ = overlay_local_rev.get();
            let _ = cx_ov.store.signals.overlay_rev.get();
            let _ = cx_ov.store.signals.composer_rev.get();
            let _ = cx_ov.store.signals.usage_rev.get();
            let _ = cx_ov.store.signals.theme_mode.get();
            let vw = cx_ov.store.signals.viewport_width.get();
            let vh = cx_ov.store.signals.viewport_height.get();
            let is_empty = cx_ov.store.signals.active_thread.get().is_empty_state();
            let theme = current_theme();
            let host_w = (vw - 64.0).clamp(320.0, 960.0);

            let slash_el = render_slash_popover(&cx_ov, &rt_ov, &theme, vh, is_empty);
            let mention_el = render_mention_popover(&cx_ov, &rt_ov, &theme, vh, is_empty);
            let toolbar_el =
                render_active_toolbar_popover(&cx_ov, &rt_ov, &theme, host_w, vh, is_empty);
            let usage_el = render_usage_detail_popover(&cx_ov, &rt_ov, &theme, vh, is_empty);
            let tpl_modal_el = render_slash_template_modal(&cx_ov, &rt_ov, &theme);
            let danger_el = render_dangerous_permission_confirm(&cx_ov, &rt_ov, &theme);

            view()
                .test_id("composer-overlays-host")
                .w_full()
                .flex()
                .flex_col()
                .when_some(danger_el, |c, el| c.child(el))
                .when_some(tpl_modal_el, |c, el| c.child(el))
                .when_some(slash_el, |c, el| c.child(el))
                .when_some(mention_el, |c, el| c.child(el))
                .when_some(toolbar_el, |c, el| c.child(el))
                .when_some(usage_el, |c, el| c.child(el))
                .into_element()
        })
    };

    // 2. Top shelf host: execution plan bar, Scheme A dock cap, queue drawer, verification banner, chips.
    let top_shelf_host = {
        let cx_top = cx.clone();
        let rt_top = Rc::clone(&runtime);
        dynamic(move || {
            let _ = cx_top.store.signals.composer_rev.get();
            let _ = cx_top.store.signals.active_thread.get();
            let _ = cx_top.store.signals.transient_rev.get();
            let _ = cx_top.store.signals.theme_mode.get();
            let _ = local_rev.get();
            let _ = queue_rev.get();
            let _ = stopwatch_tick.get();

            let theme = current_theme();
            render_top_shelf_and_chips(&cx_top, &rt_top, &theme)
        })
    };

    // 3. Stable multiline `<Input>` + clipped read-only ghost-text overlay (NEVER remounted on rev bumps!).
    let editor_value = {
        let store_val = Rc::clone(&cx.store);
        move || {
            let _ = store_val.signals.composer_rev.get();
            let _ = store_val.signals.active_thread.get();
            let model = store_val.model.borrow();
            let owner = model.active_composer_draft_key();
            model.draft_for(owner.as_deref()).to_owned()
        }
    };
    let editor_placeholder = {
        let store_ph = Rc::clone(&cx.store);
        let rt_ph = Rc::clone(&runtime);
        move || {
            let _ = store_ph.signals.composer_rev.get();
            let _ = store_ph.signals.active_thread.get();
            let _ = queue_rev.get();
            let target = snapshot_active_composer_target(&store_ph, &rt_ph);
            let owner_key = target
                .thread_id
                .as_deref()
                .map(|tid| queue_owner_key(target.remote_host_id.as_deref(), tid))
                .unwrap_or_default();
            let q_len = rt_ph.state.borrow().queue.len_for(&owner_key);
            build_composer_placeholder(target.is_running, q_len).to_owned()
        }
    };
    let editor_readonly = {
        let store_ro = Rc::clone(&cx.store);
        move || {
            let _ = store_ro.signals.composer_rev.get();
            let _ = store_ro.signals.active_thread.get();
            let _ = store_ro.signals.shutdown_closing.get();
            store_ro.signals.shutdown_closing.get_untracked()
                || store_ro.model.borrow().viewing_archived_thread.is_some()
        }
    };

    let cx_change = cx.clone();
    let rt_change = Rc::clone(&runtime);
    let cx_sel = cx.clone();
    let rt_sel = Rc::clone(&runtime);
    let store_caret = Rc::clone(&cx.store);
    let rt_caret = Rc::clone(&runtime);
    let cx_comp = cx.clone();
    let rt_comp = Rc::clone(&runtime);
    let cx_focus = cx.clone();
    let rt_focus = Rc::clone(&runtime);
    let cx_blur = cx.clone();
    let rt_blur = Rc::clone(&runtime);
    let cx_paste = cx.clone();
    let rt_paste = Rc::clone(&runtime);
    let cx_submit = cx.clone();
    let rt_submit = Rc::clone(&runtime);

    let store_inp_fg = Rc::clone(&cx.store);
    let store_inp_ph = Rc::clone(&cx.store);
    let store_inp_sz = Rc::clone(&cx.store);

    let native_input = input()
        .test_id("composer-multiline-input")
        .element_ref(&input_ref)
        .multiline(true)
        .w_full()
        .min_h(px(52.))
        .max_h(px(160.))
        .px(px(12.))
        .py(px(8.))
        .bg(Hsla::transparent_black())
        .text_size(move || {
            let _ = store_inp_sz.signals.settings_rev.get();
            px(current_theme().typo.ui_size.max(15.))
        })
        .text_color(move || {
            let _ = store_inp_fg.signals.theme_mode.get();
            current_theme().text
        })
        .placeholder_color(move || {
            let _ = store_inp_ph.signals.theme_mode.get();
            current_theme().text_faint
        })
        .value(editor_value)
        .placeholder(editor_placeholder)
        .readonly(editor_readonly)
        .submit_behavior(SubmitBehavior::Submit)
        .paste_behavior(PasteBehavior::Insert)
        .on_change(move |next_text: &str| {
            handle_composer_text_change(&cx_change, &rt_change, next_text);
        })
        .on_selection_change(move |sel: &Selection| {
            handle_composer_selection_change(&cx_sel, &rt_sel, *sel);
        })
        .on_caret_move(move |ev: &CaretEvent| {
            {
                let mut st = rt_caret.state.borrow_mut();
                st.caret_bounds = ev.bounds;
                st.bump_layout_rev();
            }
            refresh_ghost_plan_for_active_draft(&store_caret, &rt_caret, 0);
        })
        .on_composition_change(move |comp: &Composition| {
            {
                let mut st = rt_comp.state.borrow_mut();
                st.composing = comp.composing;
                st.composing_text = if comp.composing {
                    comp.text.clone()
                } else {
                    String::new()
                };
                if comp.composing {
                    st.active_ghost_plan = None;
                    st.pending_ghost_frame = None;
                    st.ghost_tracker.clear();
                    st.slash_overlay.open = false;
                    st.mention_overlay.open = false;
                    st.bump_layout_rev();
                }
            }
            rt_comp.bump_overlay_local(&cx_comp.store);
            if !comp.composing {
                refresh_ghost_plan_for_active_draft(&cx_comp.store, &rt_comp, 0);
            } else {
                rt_comp.bump_ghost();
            }
        })
        .on_focus(move || {
            rt_focus.state.borrow_mut().focused = true;
            rt_focus.bump_overlay_local(&cx_focus.store);
            refresh_ghost_plan_for_active_draft(&cx_focus.store, &rt_focus, 0);
        })
        .on_blur(move || {
            {
                let mut st = rt_blur.state.borrow_mut();
                st.invalidate_ghost_on_window_blur();
                // P2-5: close slash/mention menus on blur so focus loss never leaves stale menu keys active.
                st.slash_overlay.open = false;
                st.slash_overlay.trigger = None;
                st.mention_overlay.open = false;
                st.mention_overlay.trigger = None;
            }
            rt_blur.bump_overlay_local(&cx_blur.store);
            rt_blur.bump_ghost();
            cx_blur.dispatch(UiIntent::FlushDirtyDrafts);
        })
        .on_paste(move |ev: &PasteEvent| {
            let root = resolve_attachments_root();
            let _ = handle_composer_paste_event(&cx_paste, &rt_paste, ev, &root);
        })
        .on_submit(move |submitted_text: &str| {
            let (composing, slash_open, mention_open) = {
                let st = rt_submit.state.borrow();
                (st.composing, st.slash_overlay.open, st.mention_overlay.open)
            };

            if composing {
                return;
            }
            if slash_open {
                let _ = accept_slash_item(&cx_submit, &rt_submit, None);
                return;
            }
            if mention_open {
                let _ = accept_mention_item(&cx_submit, &rt_submit, None);
                return;
            }
            // P2-11: allow Enter submission for annotation/image/file/slash-only drafts too.
            let has_content = !submitted_text.trim().is_empty()
                || has_submittable_active_draft(&cx_submit.store, &rt_submit);
            match decide_composer_enter_action(false, false, has_content) {
                ComposerEnterAction::Submit => {
                    trigger_composer_submit_with_mode(
                        &cx_submit,
                        &rt_submit,
                        ComposerSubmitMode::Normal,
                    );
                }
                ComposerEnterAction::DeferToIme
                | ComposerEnterAction::InsertNewline
                | ComposerEnterAction::IgnoreEmpty => {}
            }
        });

    // Read-only non-interactive ghost-text overlay inside the exact same clipping container as `<Input>`.
    let ghost_overlay = {
        let store_g = Rc::clone(&cx.store);
        let rt_g = Rc::clone(&runtime);
        dynamic(move || {
            let _ = ghost_rev.get();
            let _ = store_g.signals.active_thread.get();
            let _ = store_g.signals.composer_rev.get();
            let _ = store_g.signals.theme_mode.get();
            let (cur_owner, cur_rev) = {
                let m = store_g.model.borrow();
                let o = m.active_composer_draft_key();
                let p = m.draft_payload_for(o.as_deref());
                (p.draft_key, p.version)
            };
            let plan = rt_g
                .state
                .borrow()
                .active_ghost_plan
                .clone()
                .filter(|p| p.key.owner == cur_owner && p.key.draft_rev == cur_rev);
            let Some(plan) = plan else {
                return view()
                    .test_id("composer-ghost-empty")
                    .pointer_events(PointerEvents::None)
                    .w(px(0.))
                    .h(px(0.))
                    .into_element();
            };
            let theme = current_theme();
            let ui_px = theme.typo.ui_size.max(15.0);
            let font_css = format!("400 {ui_px:.0}px {}", theme.fonts.ui_stack);
            let painter =
                build_ghost_canvas_painter(&plan, &font_css, theme.text_faint.opacity(0.85));

            let switch_pill = plan.switch_rect.map(|rect| {
                let store_sw = Rc::clone(&store_g);
                let rt_sw = Rc::clone(&rt_g);
                let label = format!("{}/{} ›", plan.candidate_index + 1, plan.candidate_total);
                view()
                    .test_id("composer-ghost-switch-pill")
                    .absolute()
                    .left(rect.origin.x)
                    .top(rect.origin.y)
                    .h(rect.size.height)
                    .px(px(6.))
                    .rounded(theme.r_chip)
                    .bg(theme.inset)
                    .border_1()
                    .border_color(theme.line)
                    .cursor_pointer()
                    .pointer_events(PointerEvents::Auto)
                    .flex()
                    .items_center()
                    .on_press(move || {
                        refresh_ghost_plan_for_active_draft(&store_sw, &rt_sw, 1);
                    })
                    .child(
                        text(SharedString::from(label))
                            .text_size(px(15.))
                            .text_color(theme.text_muted),
                    )
            });

            view()
                .test_id("composer-ghost-layer")
                .absolute()
                .top(px(0.))
                .bottom(px(0.))
                .left(px(0.))
                .right(px(0.))
                .overflow_hidden()
                .pointer_events(PointerEvents::BoxNone)
                .child(
                    canvas(painter)
                        .absolute()
                        .top(px(0.))
                        .bottom(px(0.))
                        .left(px(0.))
                        .right(px(0.))
                        .pointer_events(PointerEvents::None),
                )
                .when_some(switch_pill, |layer, pill| layer.child(pill))
                .into_element()
        })
    };

    // 4. Bottom 32x32 toolbar host (Plus, Harness, Model, Thinking, Permission, Send/Queue/Stop).
    let toolbar_host = {
        let cx_tb = cx.clone();
        let rt_tb = Rc::clone(&runtime);
        dynamic(move || {
            let _ = cx_tb.store.signals.composer_rev.get();
            let _ = cx_tb.store.signals.active_thread.get();
            let _ = cx_tb.store.signals.theme_mode.get();
            let _ = local_rev.get();
            let _ = queue_rev.get();
            let _ = overlay_local_rev.get();
            let theme = current_theme();
            render_bottom_toolbar(&cx_tb, &rt_tb, &theme)
        })
    };

    // 5. Usage/context/long-session bottom strip (subscribes to `usage_rev` & `composer_rev` only).
    let usage_bar_host = {
        let cx_u = cx.clone();
        let rt_u = Rc::clone(&runtime);
        dynamic(move || {
            let _ = cx_u.store.signals.usage_rev.get();
            let _ = cx_u.store.signals.composer_rev.get();
            let _ = cx_u.store.signals.theme_mode.get();
            let theme = current_theme();
            render_composer_usage_bar(&cx_u, &rt_u, &theme)
        })
    };

    // Optical floating dock card with `GlassRole::Dock` material + `DraggedThreadRef` & OS file drop.
    let store_bg = Rc::clone(&cx.store);
    let store_bc = Rc::clone(&cx.store);
    let rt_enter = Rc::clone(&runtime);
    let rt_leave = Rc::clone(&runtime);
    let cx_drop = cx.clone();
    let rt_drop = Rc::clone(&runtime);
    let cx_fdrop = cx.clone();
    let rt_fdrop = Rc::clone(&runtime);
    let rt_fenter = Rc::clone(&runtime);
    let rt_fleave = Rc::clone(&runtime);
    let store_clip_layout = Rc::clone(&cx.store);
    let rt_clip_layout = Rc::clone(&runtime);

    let initial_theme = current_theme();
    let initial_glass = glass(
        GlassRole::Dock,
        initial_theme.mode == ThemeMode::Dark,
        !mica_enabled(),
    );

    view()
        .test_id("slot-composer-208")
        .w_full()
        .px(px(16.))
        .pb(px(12.))
        .pt(px(4.))
        .flex()
        .flex_col()
        .items_center()
        .child(
            view()
                .test_id("composer-dock-column")
                .w_full()
                .max_w(px(860.))
                .flex()
                .flex_col()
                .child(overlays_host)
                .child(
                    view()
                        .test_id("composer-optical-dock")
                        .w_full()
                        .rounded(initial_glass.radius)
                        .bg(move || {
                            let mode = store_bg.signals.theme_mode.get();
                            glass(GlassRole::Dock, mode == ThemeMode::Dark, !mica_enabled()).tint
                        })
                        .border_1()
                        .border_color(move || {
                            let mode = store_bc.signals.theme_mode.get();
                            let _ = local_rev.get();
                            let drag_active = {
                                let st = runtime.state.borrow();
                                st.drag_over_thread_ref || st.drag_over_files
                            };
                            if drag_active {
                                current_theme().brand
                            } else {
                                glass(GlassRole::Dock, mode == ThemeMode::Dark, !mica_enabled())
                                    .edge
                            }
                        })
                        .shadow(initial_glass.shadow)
                        .overflow_hidden()
                        .flex()
                        .flex_col()
                        // In-window `DraggedThreadRef` drop zone (`§5.3`, never alters text/IME).
                        .can_drop(thread_ref_can_drop())
                        .on_drag_enter(move |_: &DragEvent| {
                            rt_enter.state.borrow_mut().drag_over_thread_ref = true;
                            rt_enter.bump_local();
                        })
                        .on_drag_leave(move |_: &DragEvent| {
                            rt_leave.state.borrow_mut().drag_over_thread_ref = false;
                            rt_leave.bump_local();
                        })
                        .on_drop(move |ev: &DragEvent| {
                            if let Some(dragged) = ev.value.downcast_ref::<DraggedThreadRef>() {
                                let _ = handle_dropped_thread_ref(
                                    &cx_drop,
                                    &rt_drop,
                                    dragged.0.clone(),
                                );
                            }
                        })
                        // External OS file drop zone (filters out `thread://` URIs, enforces remote caps).
                        .on_file_drag_enter(move |_: &FileDragEvent| {
                            rt_fenter.state.borrow_mut().drag_over_files = true;
                            rt_fenter.bump_local();
                        })
                        .on_file_drag_leave(move || {
                            rt_fleave.state.borrow_mut().drag_over_files = false;
                            rt_fleave.bump_local();
                        })
                        .on_file_drop(move |ev: &FileDropEvent| {
                            let root = resolve_attachments_root();
                            let _ =
                                handle_external_file_uris(&cx_fdrop, &rt_fdrop, &ev.uris, &root);
                        })
                        .child(top_shelf_host)
                        .child(
                            view()
                                .test_id("composer-editor-clip-host")
                                .relative()
                                .w_full()
                                .overflow_hidden()
                                .on_layout(move |bounds: &Bounds<Points>| {
                                    let changed = {
                                        let mut st = rt_clip_layout.state.borrow_mut();
                                        let next_clip = Bounds {
                                            origin: point(px(12.), px(8.)),
                                            size: size(
                                                px((bounds.size.width.0 - 24.0).max(0.0)),
                                                px((bounds.size.height.0 - 16.0).max(0.0)),
                                            ),
                                        };
                                        if st.editor_clip_bounds != next_clip {
                                            st.editor_clip_bounds = next_clip;
                                            st.bump_layout_rev();
                                            true
                                        } else {
                                            false
                                        }
                                    };
                                    if changed {
                                        refresh_ghost_plan_for_active_draft(
                                            &store_clip_layout,
                                            &rt_clip_layout,
                                            0,
                                        );
                                    }
                                })
                                .child(native_input)
                                .child(ghost_overlay),
                        )
                        .child(toolbar_host)
                        .child(usage_bar_host),
                ),
        )
        .into_element()
}

fn install_conditional_composer_keys(
    cx: &FeatureCtx,
    runtime: &Rc<ComposerRuntime>,
    input_ref: &ElementRef,
    ghost_rev: Signal<u64>,
    overlay_local_rev: Signal<u64>,
) {
    let always_opts = KeyOptions {
        scope: KeyScope::Window,
        when: When::Always,
        repeat: false,
        pass_through: false,
        for_focus: false,
        over_focused: Default::default(),
    };

    // 1. `mod+enter` (`Ctrl/Cmd+Enter`, WO-134 / P1-5):
    //    - Active only while composer is focused and no IME/blocking modal is open;
    //    - When `/` or `@` or a toolbar popover is open, consumes key as no-op (never submits raw trigger);
    //    - Otherwise sends/steers draft directly (bypassing queue) or sends all queued items when empty.
    {
        let cx_mod_enter = cx.clone();
        let rt_mod_enter = Rc::clone(runtime);
        effect(move || {
            let _ = overlay_local_rev.get();
            let _ = cx_mod_enter.store.signals.overlay_rev.get();
            let active = {
                let st = rt_mod_enter.state.borrow();
                st.focused
                    && !st.composing
                    && !st.slash_template_modal.open
                    && st.pending_dangerous_permission.is_none()
                    && !has_blocking_modal_overlay(&cx_mod_enter.store)
            };
            if !active {
                return;
            }
            let cx_k = cx_mod_enter.clone();
            let rt_k = Rc::clone(&rt_mod_enter);
            on_key_with("mod+enter", always_opts, move |_| {
                let _ = handle_secondary_enter_action(&cx_k, &rt_k);
            });
        });
    }

    // 2. `/` and `@` overlay keyboard navigation (`Up`/`Down`/`Enter`/`Tab`/`Escape`),
    //    strictly gated on focus, !composing, and absence of blocking modals (`P2-5`).
    {
        let cx_menu = cx.clone();
        let rt_menu = Rc::clone(runtime);
        effect(move || {
            let _ = overlay_local_rev.get();
            let _ = cx_menu.store.signals.overlay_rev.get();
            let (focused, slash_open, mention_open, composing, blocked) = {
                let st = rt_menu.state.borrow();
                (
                    st.focused,
                    st.slash_overlay.open,
                    st.mention_overlay.open,
                    st.composing,
                    st.slash_template_modal.open
                        || st.pending_dangerous_permission.is_some()
                        || has_blocking_modal_overlay(&cx_menu.store),
                )
            };
            if !focused || composing || blocked || (!slash_open && !mention_open) {
                return;
            }
            for (stroke, delta) in [("up", -1_isize), ("down", 1_isize)] {
                let store_k = Rc::clone(&cx_menu.store);
                let rt_k = Rc::clone(&rt_menu);
                on_key_with(stroke, always_opts, move |_| {
                    if has_blocking_modal_overlay(&store_k) || !rt_k.state.borrow().focused {
                        return;
                    }
                    if slash_open {
                        let _ = move_slash_selection(&store_k, &rt_k, delta);
                    } else if mention_open {
                        let _ = move_mention_selection(&store_k, &rt_k, delta);
                    }
                });
            }
            for stroke in ["tab", "enter"] {
                let cx_k = cx_menu.clone();
                let rt_k = Rc::clone(&rt_menu);
                on_key_with(stroke, always_opts, move |_| {
                    if has_blocking_modal_overlay(&cx_k.store) || !rt_k.state.borrow().focused {
                        return;
                    }
                    if slash_open {
                        let _ = accept_slash_item(&cx_k, &rt_k, None);
                    } else if mention_open {
                        let _ = accept_mention_item(&cx_k, &rt_k, None);
                    }
                });
            }
            {
                let store_k = Rc::clone(&cx_menu.store);
                let rt_k = Rc::clone(&rt_menu);
                on_key_with("escape", always_opts, move |_| {
                    if has_blocking_modal_overlay(&store_k) || !rt_k.state.borrow().focused {
                        return;
                    }
                    if slash_open {
                        let cur = {
                            let m = store_k.model.borrow();
                            let o = m.active_composer_draft_key();
                            m.draft_for(o.as_deref()).to_owned()
                        };
                        rt_k.state.borrow_mut().slash_overlay.dismissed_for_text = Some(cur);
                        close_slash_menu(&store_k, &rt_k);
                    } else if mention_open {
                        let cur = {
                            let m = store_k.model.borrow();
                            let o = m.active_composer_draft_key();
                            m.draft_for(o.as_deref()).to_owned()
                        };
                        rt_k.state.borrow_mut().mention_overlay.dismissed_for_text = Some(cur);
                        close_mention_menu(&store_k, &rt_k);
                    }
                });
            }
        });
    }

    // 3. Ghost-text prediction keys (`Tab`, `Esc`, `Alt+[`, `Alt+]`, plus `Up`/`Down` when >1 candidate).
    // Strictly bound ONLY when a verified presented ghost plan matches current `(owner, draft_rev, selection)` (`P1-4`)!
    {
        let store_g = Rc::clone(&cx.store);
        let rt_g = Rc::clone(runtime);
        let inp_ref = input_ref.clone();
        effect(move || {
            let _ = ghost_rev.get();
            let _ = overlay_local_rev.get();
            let _ = store_g.signals.overlay_rev.get();
            let _ = store_g.signals.active_thread.get();
            let _ = store_g.signals.composer_rev.get();
            let (can_tab, multi_candidates) = {
                let st = rt_g.state.borrow();
                let Some(ref plan) = st.active_ghost_plan else {
                    return;
                };
                let (current_owner, current_draft_rev, draft) = {
                    let m = store_g.model.borrow();
                    let o = m.active_composer_draft_key();
                    let p = m.draft_payload_for(o.as_deref());
                    (p.draft_key, p.version, p.text)
                };
                let gate = PredictionInput {
                    focused: st.focused,
                    owner_matches: plan.key.owner == current_owner,
                    composing: st.composing,
                    popup: st.open_popover.is_some()
                        || st.slash_template_modal.open
                        || st.pending_dangerous_permission.is_some()
                        || has_blocking_modal_overlay(&store_g),
                    mention: st.mention_overlay.open,
                    slash: st.slash_overlay.open,
                    single_caret: PredictionInput::single_caret_selection(st.selection),
                    at_end: PredictionInput::is_caret_at_utf16_end(&draft, st.selection),
                };
                let ok = can_accept_ghost_tab(
                    &st.ghost_tracker,
                    plan,
                    st.consumed_ghost_key.as_ref(),
                    gate,
                    &current_owner,
                    current_draft_rev,
                    &draft,
                    st.selection,
                    &st.window_id,
                    1,
                );
                (ok, plan.candidate_total > 1)
            };

            if !can_tab {
                return;
            }

            // Tab: invalidate key first, release `RefMut`, then call `ElementRef::insert_text(full_suffix)` ONCE (`P2-16`).
            {
                let store_tab = Rc::clone(&store_g);
                let rt_tab = Rc::clone(&rt_g);
                let ref_tab = inp_ref.clone();
                on_key_with("tab", always_opts, move |_| {
                    let (current_owner, current_draft_rev, draft) = {
                        let m = store_tab.model.borrow();
                        let o = m.active_composer_draft_key();
                        let p = m.draft_payload_for(o.as_deref());
                        (p.draft_key, p.version, p.text)
                    };
                    let mut suffix_to_insert: Option<String> = None;
                    {
                        let mut st = rt_tab.state.borrow_mut();
                        let Some(plan) = st.active_ghost_plan.clone() else {
                            return;
                        };
                        let gate = PredictionInput {
                            focused: st.focused,
                            owner_matches: plan.key.owner == current_owner,
                            composing: st.composing,
                            popup: st.open_popover.is_some()
                                || st.slash_template_modal.open
                                || st.pending_dangerous_permission.is_some()
                                || has_blocking_modal_overlay(&store_tab),
                            mention: st.mention_overlay.open,
                            slash: st.slash_overlay.open,
                            single_caret: PredictionInput::single_caret_selection(st.selection),
                            at_end: PredictionInput::is_caret_at_utf16_end(&draft, st.selection),
                        };
                        let sel = st.selection;
                        let win_id = st.window_id.clone();
                        let mut consumed = st.consumed_ghost_key.take();
                        let res = accept_ghost_tab_with(
                            &mut st.ghost_tracker,
                            &plan,
                            &mut consumed,
                            gate,
                            &current_owner,
                            current_draft_rev,
                            &draft,
                            sel,
                            &win_id,
                            1,
                            |full_suffix| {
                                suffix_to_insert = Some(full_suffix.to_owned());
                            },
                        );
                        st.consumed_ghost_key = consumed;
                        if res.is_some() {
                            st.active_ghost_plan = None;
                            st.pending_ghost_frame = None;
                        }
                    }
                    // RefCell borrow is now released before invoking native `insert_text` (`P2-16`).
                    if let Some(suffix) = suffix_to_insert {
                        ref_tab.insert_text(suffix);
                        rt_tab.bump_ghost();
                    }
                });
            }

            // Esc: dismiss current owner & draft snapshot only.
            {
                let store_esc = Rc::clone(&store_g);
                let rt_esc = Rc::clone(&rt_g);
                on_key_with("escape", always_opts, move |_| {
                    let (owner_key, draft) = {
                        let m = store_esc.model.borrow();
                        let o = m.active_composer_draft_key();
                        let p = m.draft_payload_for(o.as_deref());
                        (p.draft_key, p.text)
                    };
                    {
                        let mut st = rt_esc.state.borrow_mut();
                        st.predictions.dismiss(&owner_key, &draft);
                        st.ghost_tracker.invalidate_owner(&owner_key);
                        st.active_ghost_plan = None;
                        st.pending_ghost_frame = None;
                    }
                    rt_esc.bump_ghost();
                });
            }

            // Alt+[ / Alt+]: cycle candidates backward/forward.
            for (stroke, step) in [("alt+[", -1_isize), ("alt+]", 1_isize)] {
                let store_cyc = Rc::clone(&store_g);
                let rt_cyc = Rc::clone(&rt_g);
                on_key_with(stroke, always_opts, move |_| {
                    refresh_ghost_plan_for_active_draft(&store_cyc, &rt_cyc, step);
                });
            }

            // Bare Up/Down: cycle ONLY when >1 candidate is genuinely presented (`DECISION-MEMO §3.2`).
            if multi_candidates {
                for (stroke, step) in [("up", -1_isize), ("down", 1_isize)] {
                    let store_arr = Rc::clone(&store_g);
                    let rt_arr = Rc::clone(&rt_g);
                    on_key_with(stroke, always_opts, move |_| {
                        refresh_ghost_plan_for_active_draft(&store_arr, &rt_arr, step);
                    });
                }
            }
        });
    }
}

fn render_top_shelf_and_chips(
    cx: &FeatureCtx,
    runtime: &Rc<ComposerRuntime>,
    theme: &NshTheme,
) -> AnyElement {
    let target = snapshot_active_composer_target(&cx.store, runtime);
    let is_empty_state = target.thread_id.is_none() && !target.is_remote;
    let owner_key = target
        .thread_id
        .as_deref()
        .map(|tid| queue_owner_key(target.remote_host_id.as_deref(), tid))
        .unwrap_or_default();

    let (
        queued_items,
        queue_expanded,
        queue_paused,
        plan_expanded,
        confirmed_slash,
        local_notice,
        elapsed_secs,
    ) = {
        let mut st = runtime.state.borrow_mut();
        let items = st.queue.items_for(&owner_key);
        let q_exp = st.queue.is_drawer_expanded(&owner_key);
        let q_paused = !owner_key.is_empty() && st.queue.is_paused(&owner_key);
        let p_exp = target
            .thread_id
            .as_deref()
            .is_some_and(|tid| st.expanded_plans.contains(tid));
        let slash = st
            .confirmed_slash_by_draft
            .get(&target.draft.draft_key)
            .cloned();
        let notice = st.local_notice.clone();
        let elapsed = if target.is_running {
            let started = st
                .running_started_at
                .entry(owner_key.clone())
                .or_insert_with(Instant::now);
            started.elapsed().as_secs()
        } else {
            st.running_started_at.remove(&owner_key);
            0
        };
        (items, q_exp, q_paused, p_exp, slash, notice, elapsed)
    };

    let plan_opt = target
        .thread_id
        .as_deref()
        .and_then(|tid| cx.store.model.borrow().agy_plan_for(tid).cloned())
        .filter(|p| !p.is_empty());

    let dock_cap = compute_dock_cap_state(
        is_empty_state,
        target.is_running,
        target.has_pending_interaction,
        elapsed_secs,
        queued_items.len(),
    );

    let ui_font = px(theme.typo.ui_sm_size.max(15.));
    let target_owner_opt = match target.draft_owner.clone() {
        None => DraftTarget::LocalNewThread.into_target_owner(),
        Some(o) => DraftTarget::Thread(o).into_target_owner(),
    };

    let mut col = view()
        .test_id("composer-top-shelf")
        .w_full()
        .flex()
        .flex_col();

    // 1. Scheme A Unified Dock Cap (running stopwatch / waiting user / queued toggle + stop button)
    if let Some(sig) = match dock_cap.kind {
        DockCapKind::WaitingUser => Some(theme.signal(SignalPriority::Pending)),
        DockCapKind::Running => Some(theme.signal(SignalPriority::Running)),
        DockCapKind::QueuedIdle => Some(theme.signal(SignalPriority::Idle)),
        DockCapKind::Hidden => None,
    } {
        let cx_pending = cx.clone();
        let cx_stop = cx.clone();
        let rt_stop = Rc::clone(runtime);
        let rt_qtoggle = Rc::clone(runtime);
        let rt_qresume = Rc::clone(runtime);
        let q_owner_toggle = owner_key.clone();
        let q_owner_resume = owner_key.clone();
        let stop_tid = target.thread_id.clone();
        let stop_host = target.remote_host_id.clone();

        col = col.child(
            view()
                .test_id("composer-dock-cap")
                .w_full()
                .min_h(px(40.))
                .px(px(12.))
                .py(px(6.))
                .bg(sig.bg)
                .border_b_1()
                .border_color(theme.line)
                .flex()
                .flex_row()
                .items_center()
                .justify_between()
                .gap(px(8.))
                .child(
                    text(SharedString::from(dock_cap.status_text))
                        .text_size(ui_font)
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(sig.ink),
                )
                .child(
                    view()
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(6.))
                        .when(dock_cap.show_go_pending, |r| {
                            r.child(
                                view()
                                    .test_id("btn-dock-go-pending")
                                    .px(px(10.))
                                    .h(px(28.))
                                    .rounded(theme.r_control)
                                    .bg(theme.brand)
                                    .cursor_pointer()
                                    .flex()
                                    .items_center()
                                    .on_press(move || {
                                        cx_pending.dispatch(UiIntent::OpenRightRoute(
                                            RightPanelRoute::Review(ReviewSubTab::Pending),
                                        ));
                                    })
                                    .child(
                                        text("去处理")
                                            .text_size(ui_font)
                                            .text_color(theme.brand_fg),
                                    ),
                            )
                        })
                        .when(dock_cap.show_queue_toggle, |r| {
                            r.child(
                                view()
                                    .test_id("btn-dock-queue-toggle")
                                    .px(px(10.))
                                    .h(px(28.))
                                    .rounded(theme.r_control)
                                    .bg(theme.inset)
                                    .border_1()
                                    .border_color(theme.line)
                                    .cursor_pointer()
                                    .flex()
                                    .items_center()
                                    .on_press(move || {
                                        rt_qtoggle
                                            .state
                                            .borrow_mut()
                                            .queue
                                            .toggle_drawer(&q_owner_toggle);
                                        rt_qtoggle.bump_queue();
                                    })
                                    .child(
                                        text(SharedString::from(format!(
                                            "队列 ({}) {}",
                                            dock_cap.queued_count,
                                            if queue_expanded { "▾" } else { "▸" }
                                        )))
                                        .text_size(ui_font)
                                        .text_color(theme.text),
                                    ),
                            )
                        })
                        .when(queue_paused && !queued_items.is_empty(), |r| {
                            r.child(
                                view()
                                    .test_id("btn-dock-queue-resume")
                                    .px(px(10.))
                                    .h(px(28.))
                                    .rounded(theme.r_control)
                                    .bg(theme.inset)
                                    .border_1()
                                    .border_color(theme.line)
                                    .cursor_pointer()
                                    .flex()
                                    .items_center()
                                    .on_press(move || {
                                        let _ =
                                            resume_queue_for_owner(&rt_qresume, &q_owner_resume);
                                    })
                                    .child(
                                        text("恢复队列").text_size(ui_font).text_color(theme.brand),
                                    ),
                            )
                        })
                        .when(dock_cap.show_stop, |r| {
                            r.child(
                                view()
                                    .test_id("btn-dock-cap-stop")
                                    .px(px(10.))
                                    .h(px(28.))
                                    .rounded(theme.r_control)
                                    .bg(theme.signal(SignalPriority::Error).bg)
                                    .border_1()
                                    .border_color(theme.signal(SignalPriority::Error).border)
                                    .cursor_pointer()
                                    .flex()
                                    .items_center()
                                    .on_press(move || {
                                        dispatch_stop_active_turn(
                                            &cx_stop,
                                            &rt_stop,
                                            stop_host.clone(),
                                            stop_tid.clone(),
                                        );
                                    })
                                    .child(
                                        text("停止").text_size(ui_font).text_color(theme.bad_ink),
                                    ),
                            )
                        }),
                ),
        );
    }

    // 2. Embedded queue drawer when expanded and non-empty
    if queue_expanded && !queued_items.is_empty() {
        let mut q_box = view()
            .test_id("composer-queue-drawer")
            .w_full()
            .px(px(12.))
            .py(px(6.))
            .border_b_1()
            .border_color(theme.line)
            .flex()
            .flex_col()
            .gap(px(4.));
        for (idx, item) in queued_items.iter().enumerate() {
            let store_steer = Rc::clone(&cx.store);
            let rt_steer = Rc::clone(runtime);
            let owner_steer = item.owner_key.clone();
            let qid_steer = item.queue_id;

            let store_edit = Rc::clone(&cx.store);
            let rt_edit = Rc::clone(runtime);
            let owner_edit = item.owner_key.clone();
            let qid_edit = item.queue_id;

            let store_del = Rc::clone(&cx.store);
            let rt_del = Rc::clone(runtime);
            let owner_del = item.owner_key.clone();
            let qid_del = item.queue_id;

            q_box = q_box.child(
                view()
                    .test_id(&format!("composer-queue-row-{}", item.queue_id))
                    .px(px(8.))
                    .py(px(4.))
                    .rounded(theme.r_chip)
                    .bg(theme.inset)
                    .border_1()
                    .border_color(theme.line)
                    .flex()
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .gap(px(8.))
                    .child(
                        text(SharedString::from(format!("#{} {}", idx + 1, item.summary)))
                            .text_size(ui_font)
                            .text_color(theme.text)
                            .truncate()
                            .flex_1(),
                    )
                    .child(
                        view()
                            .flex()
                            .flex_row()
                            .gap(px(4.))
                            .child(
                                view()
                                    .test_id(&format!("btn-queue-steer-{}", item.queue_id))
                                    .px(px(8.))
                                    .h(px(28.))
                                    .rounded(theme.r_chip)
                                    .bg(theme.raised)
                                    .cursor_pointer()
                                    .flex()
                                    .items_center()
                                    .on_press(move || {
                                        let _ = dispatch_queued_item_now(
                                            &store_steer,
                                            &rt_steer,
                                            &owner_steer,
                                            qid_steer,
                                        );
                                    })
                                    .child(
                                        text("立即发").text_size(ui_font).text_color(theme.brand),
                                    ),
                            )
                            .child(
                                view()
                                    .test_id(&format!("btn-queue-edit-{}", item.queue_id))
                                    .px(px(8.))
                                    .h(px(28.))
                                    .rounded(theme.r_chip)
                                    .bg(theme.raised)
                                    .cursor_pointer()
                                    .flex()
                                    .items_center()
                                    .on_press(move || {
                                        let _ = edit_queued_item_in_composer(
                                            &store_edit,
                                            &rt_edit,
                                            &owner_edit,
                                            qid_edit,
                                        );
                                    })
                                    .child(
                                        text("编辑")
                                            .text_size(ui_font)
                                            .text_color(theme.text_muted),
                                    ),
                            )
                            .child(
                                view()
                                    .test_id(&format!("btn-queue-del-{}", item.queue_id))
                                    .w(px(28.))
                                    .h(px(28.))
                                    .rounded(theme.r_chip)
                                    .bg(theme.raised)
                                    .cursor_pointer()
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .on_press(move || {
                                        let _ = remove_queued_item_for_composer(
                                            &store_del, &rt_del, &owner_del, qid_del,
                                        );
                                    })
                                    .child(text("×").text_size(ui_font).text_color(theme.bad_ink)),
                            ),
                    ),
            );
        }
        col = col.child(q_box);
    }

    // 3. Collapsible execution plan bar (`WO-050`)
    if let Some(plan) = plan_opt {
        let rt_plan = Rc::clone(runtime);
        let plan_tid = target.thread_id.clone().unwrap_or_default();
        let mut plan_box = view()
            .test_id("composer-execution-plan-bar")
            .w_full()
            .px(px(12.))
            .py(px(6.))
            .border_b_1()
            .border_color(theme.line)
            .flex()
            .flex_col()
            .gap(px(4.))
            .child(
                view()
                    .cursor_pointer()
                    .flex()
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .on_press(move || {
                        let mut st = rt_plan.state.borrow_mut();
                        if !st.expanded_plans.remove(&plan_tid) {
                            st.expanded_plans.insert(plan_tid.clone());
                        }
                        drop(st);
                        rt_plan.bump_local();
                    })
                    .child(
                        text(SharedString::from(plan.header_summary()))
                            .text_size(ui_font)
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(theme.text),
                    )
                    .child(
                        text(if plan_expanded {
                            "收起 ▾"
                        } else {
                            "展开 ▸"
                        })
                        .text_size(ui_font)
                        .text_color(theme.text_muted),
                    ),
            );
        if plan_expanded {
            for step in &plan.entries {
                let mark = match step.status {
                    AgyPlanStepStatus::Completed => "✓",
                    AgyPlanStepStatus::InProgress => "●",
                    AgyPlanStepStatus::Failed => "✕",
                    AgyPlanStepStatus::Skipped => "–",
                    AgyPlanStepStatus::Pending => "○",
                };
                plan_box = plan_box.child(
                    text(SharedString::from(format!("{mark} {}", step.content)))
                        .text_size(ui_font)
                        .text_color(theme.text_muted),
                );
            }
        }
        col = col.child(plan_box);
    }

    // 4. Remote-create verification banner & local notice
    let verification_banner = render_remote_create_verification_banner(cx, theme);
    let rejection_notice = local_notice.or_else(|| {
        cx.store
            .transient
            .borrow()
            .last_submit_rejection
            .clone()
            .map(|m| (true, m))
    });

    let annotation_shelf =
        render_annotation_shelf(cx, runtime, theme, &target.draft, target_owner_opt.clone());
    let chip_tray = render_composer_chip_tray(
        cx,
        runtime,
        theme,
        &target.draft,
        confirmed_slash.as_ref(),
        target.is_remote,
        target_owner_opt,
    );

    if verification_banner.is_some()
        || rejection_notice.is_some()
        || annotation_shelf.is_some()
        || chip_tray.is_some()
    {
        col = col.child(
            view()
                .w_full()
                .px(px(12.))
                .pt(px(8.))
                .flex()
                .flex_col()
                .gap(px(6.))
                .when_some(verification_banner, |c, el| c.child(el))
                .when_some(rejection_notice, |c, (is_err, msg)| {
                    c.child(
                        view()
                            .test_id("composer-local-notice")
                            .px(px(10.))
                            .py(px(6.))
                            .rounded(theme.r_control)
                            .bg(if is_err {
                                theme.signal(SignalPriority::Error).bg
                            } else {
                                theme.signal(SignalPriority::Pending).bg
                            })
                            .child(text(SharedString::from(msg)).text_size(ui_font).text_color(
                                if is_err {
                                    theme.bad_ink
                                } else {
                                    theme.caution_ink
                                },
                            )),
                    )
                })
                .when_some(annotation_shelf, |c, el| c.child(el))
                .when_some(chip_tray, |c, el| c.child(el)),
        );
    }

    col.into_element()
}

fn render_bottom_toolbar(
    cx: &FeatureCtx,
    runtime: &Rc<ComposerRuntime>,
    theme: &NshTheme,
) -> AnyElement {
    let target = snapshot_active_composer_target(&cx.store, runtime);
    let agy_mode = select_composer_agy_mode(&cx.store);
    let ui_font = px(theme.typo.ui_sm_size.max(15.));
    let hover_bg = theme.hover;

    let store_plus = Rc::clone(&cx.store);
    let rt_plus = Rc::clone(runtime);
    let store_harness = Rc::clone(&cx.store);
    let rt_harness = Rc::clone(runtime);
    let store_model = Rc::clone(&cx.store);
    let rt_model = Rc::clone(runtime);
    let store_think = Rc::clone(&cx.store);
    let rt_think = Rc::clone(runtime);
    let store_perm = Rc::clone(&cx.store);
    let rt_perm = Rc::clone(runtime);

    let model_label = target
        .model_id
        .clone()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| "默认模型".to_owned());
    let thinking_label = target
        .thinking_level
        .map(workbench_core::model::ThinkingLevel::label)
        .unwrap_or("高");
    // P0-01: NEVER mount the local permission switcher pill for remote threads or remote new-thread drafts!
    let is_remote_target = target.is_remote || target.remote_host_id.is_some();
    let perm_pill = if is_remote_target {
        None
    } else {
        agy_mode.mode_view.as_ref().map(|mv| {
            let effective_mode_id =
                if mv.thread_id.is_none() && agy_mode.harness == HarnessKind::Codex {
                    active_staged_local_codex_permission_mode(&cx.store).unwrap_or_default()
                } else {
                    mv.mode_id.clone()
                };
            let open = runtime.state.borrow().open_popover == Some(ComposerPopoverKind::Permission);
            let (bg, border, fg) = theme.agy_mode_badge_colors(&effective_mode_id, open);
            let label = agy_mode_label(&effective_mode_id).to_owned();
            with_neutral_focus(
                view()
                    .test_id("btn-composer-permission")
                    .h(px(COMPOSER_ICON_BTN_SIZE))
                    .px(px(10.))
                    .rounded(theme.r_control)
                    .bg(bg)
                    .border_1()
                    .border_color(border)
                    .cursor_pointer()
                    .flex()
                    .items_center()
                    .on_press(move || {
                        let _ = toggle_composer_popover(
                            &store_perm,
                            &rt_perm,
                            ComposerPopoverKind::Permission,
                        );
                    })
                    .child(
                        text(SharedString::from(label))
                            .text_size(ui_font)
                            .text_color(fg),
                    ),
                theme,
            )
        })
    };

    let cx_primary = cx.clone();
    let rt_primary = Rc::clone(runtime);
    let cx_stop_btn = cx.clone();
    let rt_stop_btn = Rc::clone(runtime);
    let stop_tid = target.thread_id.clone();
    let stop_host = target.remote_host_id.clone();

    let has_valid_draft = !target.draft.text.trim().is_empty()
        || !target.draft.annotations.is_empty()
        || !target.draft.images.is_empty()
        || !target.draft.files.is_empty();

    let primary_btn = if target.is_running && !has_valid_draft {
        with_neutral_focus(
            view()
                .test_id("btn-composer-primary-stop")
                .w(px(COMPOSER_ICON_BTN_SIZE))
                .h(px(COMPOSER_ICON_BTN_SIZE))
                .rounded(theme.r_control)
                .bg(theme.bad)
                .cursor_pointer()
                .flex()
                .items_center()
                .justify_center()
                .on_press(move || {
                    dispatch_stop_active_turn(
                        &cx_stop_btn,
                        &rt_stop_btn,
                        stop_host.clone(),
                        stop_tid.clone(),
                    );
                })
                .child(text("■").text_size(ui_font).text_color(theme.brand_fg)),
            theme,
        )
    } else {
        let icon = if target.is_running { "+" } else { "↑" };
        let enabled = has_valid_draft && !target.is_archived;
        with_neutral_focus(
            view()
                .test_id("btn-composer-primary-send")
                .w(px(COMPOSER_ICON_BTN_SIZE))
                .h(px(COMPOSER_ICON_BTN_SIZE))
                .rounded(theme.r_control)
                .bg(if enabled { theme.brand } else { theme.inset })
                .cursor_pointer()
                .flex()
                .items_center()
                .justify_center()
                .on_press(move || {
                    if enabled {
                        trigger_composer_submit(&cx_primary, &rt_primary, target.is_running);
                    }
                })
                .child(
                    text(icon)
                        .text_size(ui_font)
                        .font_weight(FontWeight::BOLD)
                        .text_color(if enabled {
                            theme.brand_fg
                        } else {
                            theme.text_ghost
                        }),
                ),
            theme,
        )
    };

    view()
        .test_id("composer-bottom-toolbar")
        .w_full()
        .px(px(10.))
        .py(px(6.))
        .flex()
        .flex_row()
        .items_center()
        .justify_between()
        .gap(px(8.))
        .child(
            view()
                .flex()
                .flex_row()
                .flex_wrap()
                .items_center()
                .gap(px(6.))
                // 32x32 Plus button
                .child(with_neutral_focus(
                    view()
                        .test_id("btn-composer-plus")
                        .w(px(COMPOSER_ICON_BTN_SIZE))
                        .h(px(COMPOSER_ICON_BTN_SIZE))
                        .rounded(theme.r_control)
                        .bg(theme.inset)
                        .border_1()
                        .border_color(theme.line)
                        .cursor_pointer()
                        .hover(move |s| s.bg(hover_bg))
                        .flex()
                        .items_center()
                        .justify_center()
                        .on_press(move || {
                            let _ = toggle_composer_popover(
                                &store_plus,
                                &rt_plus,
                                ComposerPopoverKind::Plus,
                            );
                        })
                        .child(text("+").text_size(ui_font).text_color(theme.text)),
                    theme,
                ))
                // Harness capsule
                .child(with_neutral_focus(
                    view()
                        .test_id("btn-composer-harness")
                        .h(px(COMPOSER_ICON_BTN_SIZE))
                        .px(px(10.))
                        .rounded(theme.r_control)
                        .bg(theme.inset)
                        .border_1()
                        .border_color(theme.line)
                        .cursor_pointer()
                        .hover(move |s| s.bg(hover_bg))
                        .flex()
                        .items_center()
                        .on_press(move || {
                            let _ = toggle_composer_popover(
                                &store_harness,
                                &rt_harness,
                                ComposerPopoverKind::Harness,
                            );
                        })
                        .child(
                            text(target.harness.label())
                                .text_size(ui_font)
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(theme.text),
                        ),
                    theme,
                ))
                // Model capsule
                .child(with_neutral_focus(
                    view()
                        .test_id("btn-composer-model")
                        .h(px(COMPOSER_ICON_BTN_SIZE))
                        .max_w(px(240.))
                        .px(px(10.))
                        .rounded(theme.r_control)
                        .bg(theme.inset)
                        .border_1()
                        .border_color(theme.line)
                        .cursor_pointer()
                        .hover(move |s| s.bg(hover_bg))
                        .flex()
                        .items_center()
                        .on_press(move || {
                            let _ = toggle_composer_popover(
                                &store_model,
                                &rt_model,
                                ComposerPopoverKind::Model,
                            );
                        })
                        .child(
                            text(SharedString::from(model_label))
                                .text_size(ui_font)
                                .text_color(theme.text)
                                .truncate(),
                        ),
                    theme,
                ))
                // Thinking capsule
                .child(with_neutral_focus(
                    view()
                        .test_id("btn-composer-thinking")
                        .h(px(COMPOSER_ICON_BTN_SIZE))
                        .px(px(10.))
                        .rounded(theme.r_control)
                        .bg(theme.inset)
                        .border_1()
                        .border_color(theme.line)
                        .cursor_pointer()
                        .hover(move |s| s.bg(hover_bg))
                        .flex()
                        .items_center()
                        .on_press(move || {
                            let _ = toggle_composer_popover(
                                &store_think,
                                &rt_think,
                                ComposerPopoverKind::Thinking,
                            );
                        })
                        .child(
                            text(SharedString::from(format!("思考·{thinking_label}")))
                                .text_size(ui_font)
                                .text_color(theme.text_muted),
                        ),
                    theme,
                ))
                .when_some(perm_pill, |row, pill| row.child(pill)),
        )
        .child(
            view()
                .flex()
                .flex_row()
                .items_center()
                .gap(px(6.))
                .child(primary_btn),
        )
        .into_element()
}

/// Shared stop-button handler for BOTH `btn-dock-cap-stop` and `btn-composer-primary-stop`
/// (`WO-209c`, `R2-P1-02`).
///
/// Synchronously records `stop_pending` AND pauses automatic follow-up dequeue for the exact
/// local/remote owner key BEFORE dispatching `StopTurn` / `StopRemoteThread`, eliminating the
/// window where a natural `Running -> Completed` push arrives ahead of the stop ack.
pub fn dispatch_stop_active_turn(
    cx: &FeatureCtx,
    runtime: &ComposerRuntime,
    remote_host_id: Option<String>,
    thread_id: Option<String>,
) {
    let Some(tid) = thread_id
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
    else {
        return;
    };
    let host_clean = remote_host_id
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty());
    let owner_key = queue_owner_key(host_clean.as_deref(), &tid);
    let cancelled_preflight_ids = {
        let mut st = runtime.state.borrow_mut();
        st.stop_pending_threads.insert(owner_key.clone());
        st.queue.pause_owner(&owner_key);
        st.remove_pending_preflight_for_queue_owner(&owner_key)
    };
    if !cancelled_preflight_ids.is_empty() {
        super::preflight::cleanup_removed_preflight_contexts(
            &cx.store,
            runtime,
            &cancelled_preflight_ids,
        );
    }
    runtime.bump_queue();
    runtime.bump_local();

    if let Some(host_id) = host_clean {
        cx.dispatch(UiIntent::DispatchCore(Box::new(
            UiCommand::StopRemoteThread {
                host_id,
                thread_id: tid,
            },
        )));
    } else {
        cx.dispatch(UiIntent::DispatchCore(Box::new(UiCommand::StopTurn {
            thread_id: tid,
        })));
    }
}
